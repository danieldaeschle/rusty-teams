use std::collections::{HashMap, HashSet};

use chrono::{DateTime, Utc};
use rusqlite::{Row, TransactionBehavior, params};

use crate::error::Result;
use crate::models::{
    ChatPreview, ChatRecord, ChatWriting, MeetingAnswer, MemberRecord, MutedState, resolved_name,
};
use crate::retention::hide_expired_line;
use crate::store::{Store, json_ids};
use crate::time::{from_millis, optional_from_millis, optional_to_millis, to_millis};

const CHAT_COLUMNS: &str = "id, kind, title, member_summary, last_message_at, last_read_at, unread, \
     last_message_preview, last_message_sender_id, last_message_sender_name, last_message_deleted, muted, preview_at, picture_url, threaded, request, writing, meeting_answer";

/// A listing older than the stored line: its line time is older, or it has a line it cannot read
/// (no line time, not a kept line) and its last message is older than a known line (a line, a
/// deletion, or known empty).
const OLDER_LISTING: &str = "(excluded.preview_at < chats.preview_at
    OR (excluded.preview_at IS NULL AND NOT ?13 AND excluded.last_message_at < chats.preview_at))";
/// The stored line stays when the listing is older, when a listed line it cannot read is the same
/// message the stored line or deletion already came from, or when a line is known (also known
/// empty) and the listing names no newer last message than the stored one.
const KEEPS_STORED_LINE: &str = "(excluded.preview_at < chats.preview_at
    OR (excluded.preview_at IS NULL AND excluded.last_message_at <= chats.preview_at
        AND (chats.last_message_preview IS NOT NULL OR chats.last_message_deleted))
    OR (excluded.preview_at IS NULL AND chats.preview_at IS NOT NULL
        AND excluded.last_message_at <= chats.last_message_at))";

impl Store {
    pub fn upsert_chats(&self, chats: &[ChatRecord]) -> Result<()> {
        self.write_chats(chats, false).map(|_| ())
    }

    /// Like [`Store::upsert_chats`], and says whether [`Store::chat`] now reads any of the chats
    /// differently. Bookkeeping it does not read, such as a listed departure, is not compared.
    /// Each row is read right before and after its write in the write transaction, so a write
    /// the app made meanwhile (a chat marked unread) cannot hide a change.
    pub fn upsert_chats_changed(&self, chats: &[ChatRecord]) -> Result<bool> {
        self.write_chats(chats, true)
    }

    fn write_chats(&self, chats: &[ChatRecord], compare: bool) -> Result<bool> {
        let mut connection = self.lock()?;
        // A comparing write reads first, so it reserves the writer before that read, as the
        // message writes do.
        let behavior = if compare {
            TransactionBehavior::Immediate
        } else {
            TransactionBehavior::Deferred
        };
        let transaction = connection.transaction_with_behavior(behavior)?;
        let mut changed = false;
        {
            let sql = format!(
                "INSERT INTO chats (id, kind, title, member_summary, last_message_at, last_read_at, unread,
                    last_message_preview, last_message_sender_id, last_message_sender_name, last_message_deleted, preview_at, picture_url,
                    listed_departure_at, threaded, request, writing)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?14, ?16, CASE WHEN ?19 THEN ?5 END, ?20, ?21, ?22)
                 ON CONFLICT (id) DO UPDATE SET
                    kind = excluded.kind,
                    title = CASE WHEN excluded.title IN ('(only you)', 'Unknown User') AND chats.title NOT IN ('', '?', '(only you)', 'Unknown User')
                        THEN chats.title ELSE excluded.title END,
                    member_summary = excluded.member_summary,
                    last_message_at = CASE WHEN ?19 THEN COALESCE(chats.last_message_at, excluded.last_message_at)
                        WHEN ?15 THEN COALESCE((
                        SELECT MAX(created_at) FROM messages
                        WHERE conversation_id = excluded.id
                          AND (call_event_json IS NULL OR NOT json_valid(call_event_json)
                               OR COALESCE(json_extract(call_event_json, '$.roster.change'), 'Added') = 'Added')
                    ), excluded.last_message_at)
                        WHEN {older_listing}
                            THEN MAX(COALESCE(excluded.last_message_at, chats.last_message_at), COALESCE(chats.last_message_at, excluded.last_message_at))
                        ELSE excluded.last_message_at END,
                    last_read_at = CASE WHEN ?23 OR (?18 AND NOT COALESCE({older_listing}, FALSE)) THEN excluded.last_read_at
                         ELSE COALESCE(MAX(chats.last_read_at, excluded.last_read_at), chats.last_read_at, excluded.last_read_at)
                         END,
                    unread = CASE WHEN ?23 THEN TRUE
                         WHEN ?12 OR {older_listing} THEN chats.unread AND (
                            chats.last_message_at IS NULL
                            OR COALESCE(MAX(chats.last_read_at, excluded.last_read_at), chats.last_read_at, excluded.last_read_at) IS NULL
                            OR chats.last_message_at > COALESCE(MAX(chats.last_read_at, excluded.last_read_at), chats.last_read_at, excluded.last_read_at)
                        )
                         WHEN ?18 THEN excluded.unread
                         ELSE excluded.unread AND (
                        excluded.last_message_at IS NULL
                        OR COALESCE(MAX(chats.last_read_at, excluded.last_read_at), chats.last_read_at, excluded.last_read_at) IS NULL
                        OR excluded.last_message_at > COALESCE(MAX(chats.last_read_at, excluded.last_read_at), chats.last_read_at, excluded.last_read_at)
                    ) END,
                    last_message_preview = CASE WHEN ?13 OR {keeps_line} THEN chats.last_message_preview ELSE excluded.last_message_preview END,
                    last_message_sender_id = CASE WHEN ?13 OR {keeps_line} THEN chats.last_message_sender_id ELSE excluded.last_message_sender_id END,
                    last_message_sender_name = CASE WHEN ?13 OR {keeps_line} THEN chats.last_message_sender_name ELSE excluded.last_message_sender_name END,
                    last_message_deleted = CASE WHEN ?13 OR {keeps_line} THEN chats.last_message_deleted ELSE excluded.last_message_deleted END,
                    preview_at = CASE WHEN ?13 OR {keeps_line} THEN chats.preview_at ELSE excluded.preview_at END,
                    picture_url = CASE WHEN ?17 THEN excluded.picture_url ELSE chats.picture_url END,
                    threaded = COALESCE(excluded.threaded, chats.threaded),
                    request = COALESCE(excluded.request, chats.request),
                    writing = COALESCE(excluded.writing, chats.writing),
                    listed_departure_at = CASE WHEN ?19
                        THEN COALESCE(MAX(excluded.listed_departure_at, chats.listed_departure_at), chats.listed_departure_at, excluded.listed_departure_at)
                        WHEN excluded.last_message_at >= chats.listed_departure_at THEN NULL
                        ELSE chats.listed_departure_at END",
                older_listing = OLDER_LISTING,
                keeps_line = KEEPS_STORED_LINE,
            );
            let mut upsert = transaction.prepare_cached(&sql)?;
            let mut clear_members =
                transaction.prepare_cached("DELETE FROM chat_members WHERE chat_id = ?1")?;
            let mut insert_member = transaction.prepare_cached(
                "INSERT INTO chat_members (chat_id, position, user_id, display_name) VALUES (?1, ?2, ?3, ?4)",
            )?;
            for chat in chats {
                let before = if compare {
                    read_chat(&transaction, &chat.id)?
                } else {
                    None
                };
                upsert.execute(params![
                    chat.id,
                    chat.kind,
                    chat.title,
                    chat.member_summary,
                    optional_to_millis(chat.last_message_at),
                    optional_to_millis(chat.last_read_at),
                    chat.unread,
                    chat.last_message_preview,
                    chat.last_message_sender_id,
                    chat.last_message_sender_name,
                    chat.last_message_deleted,
                    chat.last_event_system,
                    chat.keeps_stored_preview,
                    optional_to_millis(chat.preview_at),
                    chat.without_last_message,
                    chat.picture_url,
                    chat.picture_known,
                    chat.read_from_server,
                    chat.keeps_stored_time,
                    chat.threaded,
                    chat.request,
                    chat.writing.map(ChatWriting::key),
                    chat.marked_unread,
                ])?;
                hide_expired_line(&transaction, &chat.id)?;
                clear_members.execute([&chat.id])?;
                // People and bots share the table; loading splits them again by
                // the bot id prefix, so no migration is needed.
                for (position, member) in chat.members.iter().chain(&chat.bots).enumerate() {
                    insert_member.execute(params![
                        chat.id,
                        position as i64,
                        member.user_id,
                        member.display_name
                    ])?;
                }
                if compare {
                    changed |= read_chat(&transaction, &chat.id)? != before;
                }
            }
        }
        transaction.commit()?;
        Ok(changed)
    }

    pub fn chat_last_message_times(
        &self,
        chat_ids: &[String],
    ) -> Result<HashMap<String, Option<DateTime<Utc>>>> {
        if chat_ids.is_empty() {
            return Ok(HashMap::new());
        }
        let connection = self.read()?;
        let mut statement = connection.prepare_cached(
            "SELECT id, last_message_at FROM chats WHERE id IN (SELECT value FROM json_each(?1))",
        )?;
        let rows = statement.query_map([json_ids(chat_ids)], |row| {
            Ok((row.get::<_, String>(0)?, optional_from_millis(row.get(1)?)))
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// A chat's newest listed event: its time, or a departure or rename listed after it, which
    /// keeps the chat at its time. Read, hidden or cleared up to here, the same listing does not
    /// count the chat unread or bring it back.
    pub fn newest_listed_at(&self, chat_id: &str) -> Result<Option<DateTime<Utc>>> {
        let connection = self.read()?;
        let mut statement = connection.prepare_cached(
            "SELECT last_message_at, listed_departure_at FROM chats WHERE id = ?1",
        )?;
        let mut rows = statement.query_map([chat_id], |row| {
            Ok(optional_from_millis(row.get(0)?).max(optional_from_millis(row.get(1)?)))
        })?;
        Ok(rows.next().transpose()?.flatten())
    }

    /// Per chat, the listed departure or rename it keeps its stored time for, or none.
    pub fn chat_listed_departures(
        &self,
        chat_ids: &[String],
    ) -> Result<HashMap<String, Option<DateTime<Utc>>>> {
        if chat_ids.is_empty() {
            return Ok(HashMap::new());
        }
        let connection = self.read()?;
        let mut statement = connection.prepare_cached(
            "SELECT id, listed_departure_at FROM chats WHERE id IN (SELECT value FROM json_each(?1))",
        )?;
        let rows = statement.query_map([json_ids(chat_ids)], |row| {
            Ok((row.get::<_, String>(0)?, optional_from_millis(row.get(1)?)))
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Chats listed with a departure or rename newer than their time whose check for a message
    /// sent before it is not done, with that listed time: newest first, at most `limit`.
    pub fn chats_with_unchecked_departure(
        &self,
        limit: usize,
    ) -> Result<Vec<(String, DateTime<Utc>)>> {
        let connection = self.read()?;
        let mut statement = connection.prepare_cached(
            "SELECT id, listed_departure_at FROM chats
             WHERE listed_departure_at > last_message_at
               AND (departure_checked_at IS NULL OR departure_checked_at < listed_departure_at)
             ORDER BY listed_departure_at DESC, id LIMIT ?1",
        )?;
        let chats = statement
            .query_map([limit as i64], |row| {
                Ok((row.get(0)?, from_millis(row.get(1)?)))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(chats)
    }

    /// The check for the departure listed at `listed_at` is done, or given up.
    pub fn set_departure_checked(&self, chat_id: &str, listed_at: DateTime<Utc>) -> Result<()> {
        let connection = self.lock()?;
        connection.execute(
            "UPDATE chats SET departure_checked_at = ?2 WHERE id = ?1",
            params![chat_id, to_millis(listed_at)],
        )?;
        Ok(())
    }

    pub fn existing_chat_ids(&self, chat_ids: &[String]) -> Result<HashSet<String>> {
        if chat_ids.is_empty() {
            return Ok(HashSet::new());
        }
        let connection = self.read()?;
        let mut statement = connection
            .prepare_cached("SELECT id FROM chats WHERE id IN (SELECT value FROM json_each(?1))")?;
        let rows = statement.query_map([json_ids(chat_ids)], |row| row.get::<_, String>(0))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn chat_ids(&self) -> Result<HashSet<String>> {
        let connection = self.read()?;
        let mut statement = connection.prepare_cached("SELECT id FROM chats")?;
        let rows = statement.query_map([], |row| row.get::<_, String>(0))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn chat_count(&self) -> Result<usize> {
        let connection = self.read()?;
        let count: i64 =
            connection.query_row("SELECT COUNT(*) FROM chats", [], |row| row.get(0))?;
        Ok(count as usize)
    }

    pub fn remove_chats(&self, chat_ids: &[String]) -> Result<usize> {
        if chat_ids.is_empty() {
            return Ok(0);
        }
        let connection = self.lock()?;
        Ok(connection.execute(
            "DELETE FROM chats WHERE id IN (SELECT value FROM json_each(?1))",
            [json_ids(chat_ids)],
        )?)
    }

    pub fn mark_chat_read(&self, chat_id: &str, read_at: DateTime<Utc>) -> Result<()> {
        let connection = self.lock()?;
        connection.execute(
            "UPDATE chats SET unread = 0, last_read_at = ?2 WHERE id = ?1",
            params![chat_id, to_millis(read_at)],
        )?;
        Ok(())
    }

    pub fn mark_chat_unread(&self, chat_id: &str, last_read_at: DateTime<Utc>) -> Result<()> {
        let connection = self.lock()?;
        connection.execute(
            "UPDATE chats SET unread = 1, last_read_at = ?2 WHERE id = ?1",
            params![chat_id, to_millis(last_read_at)],
        )?;
        Ok(())
    }

    /// Marks the chat unread when the message is its last one and newer than its last read. Returns
    /// whether it changed.
    pub fn mark_chat_unread_since_read(
        &self,
        chat_id: &str,
        message_at: DateTime<Utc>,
    ) -> Result<bool> {
        let connection = self.lock()?;
        let changed = connection.execute(
            "UPDATE chats SET unread = 1
             WHERE id = ?1 AND NOT unread AND last_message_at <= ?2
               AND (last_read_at IS NULL OR last_read_at < ?2)",
            params![chat_id, to_millis(message_at)],
        )?;
        Ok(changed > 0)
    }

    pub fn set_chat_muted(&self, chat_id: &str, muted: bool) -> Result<()> {
        let connection = self.lock()?;
        connection.execute(
            "UPDATE chats SET muted = ?2 WHERE id = ?1",
            params![chat_id, muted],
        )?;
        Ok(())
    }

    /// The server took the change. An unmuted meeting chat no longer follows the account settings.
    pub fn confirm_chat_muted(&self, chat_id: &str, muted: bool) -> Result<()> {
        let connection = self.lock()?;
        connection.execute(
            "UPDATE chats SET muted = ?2,
                meeting_answer = CASE WHEN ?2 THEN meeting_answer ELSE ?3 END
             WHERE id = ?1",
            params![chat_id, muted, MeetingAnswer::Unmuted.key()],
        )?;
        Ok(())
    }

    pub fn apply_muted_states(&self, states: &[MutedState]) -> Result<()> {
        let mut connection = self.lock()?;
        let transaction = connection.transaction()?;
        {
            let mut update = transaction
                .prepare_cached("UPDATE chats SET muted = ?2, meeting_answer = ?3 WHERE id = ?1")?;
            for state in states {
                update.execute(params![
                    state.chat_id,
                    state.muted,
                    state.meeting_answer.map(MeetingAnswer::key)
                ])?;
            }
        }
        transaction.commit()?;
        Ok(())
    }

    /// Applies the preview when the message is at least as new as the line (a newer call keeps the
    /// line) or, without a line time, as the chat's last message. With `fill_unknown` it also fills a
    /// line never known (no line, no line time, not deleted) from an older message; only paths that
    /// read the newest messages pass it, so an older page never sets it. Moves the chat time only
    /// forward. Returns whether the row changed.
    pub fn update_chat_preview(
        &self,
        chat_id: &str,
        message_at: DateTime<Utc>,
        preview: &ChatPreview<'_>,
        fill_unknown: bool,
    ) -> Result<bool> {
        let connection = self.lock()?;
        let changed = connection.execute(
            "UPDATE chats SET last_message_at = MAX(COALESCE(last_message_at, ?2), ?2), preview_at = ?2, last_message_preview = ?3,
                last_message_sender_id = ?4, last_message_sender_name = ?5, last_message_deleted = ?6
             WHERE id = ?1
               AND (preview_at <= ?2
                    OR (preview_at IS NULL AND (last_message_at IS NULL OR last_message_at <= ?2))
                    OR (?7 AND preview_at IS NULL AND last_message_preview IS NULL AND NOT last_message_deleted))
               AND (last_message_at IS NULL OR last_message_at < ?2 OR preview_at IS NOT ?2 OR last_message_preview IS NOT ?3
                    OR last_message_sender_id IS NOT ?4 OR last_message_sender_name IS NOT ?5 OR last_message_deleted IS NOT ?6)",
            params![
                chat_id,
                to_millis(message_at),
                preview.text,
                preview.sender_id,
                preview.sender_name,
                preview.deleted,
                fill_unknown
            ],
        )?;
        Ok(changed > 0)
    }

    /// Chats among the `top_rows` first rows of the chat list ([`Self::recent_chats`] order) whose
    /// list line was never known (no line, no line time, not deleted), newest first, with the listed
    /// last message time.
    pub fn chats_with_unknown_line(&self, top_rows: usize) -> Result<Vec<(String, DateTime<Utc>)>> {
        let connection = self.read()?;
        let mut statement = connection.prepare_cached(
            "SELECT id, last_message_at FROM chats
             WHERE preview_at IS NULL AND last_message_preview IS NULL AND NOT last_message_deleted
               AND last_message_at IS NOT NULL
               AND id IN (SELECT id FROM chats
                          ORDER BY last_message_at DESC, id LIMIT ?1)
             ORDER BY last_message_at DESC, id",
        )?;
        let chats = statement
            .query_map([top_rows as i64], |row| {
                Ok((row.get(0)?, from_millis(row.get(1)?)))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(chats)
    }

    /// Writes a list line read from the chat's newest messages, and only the line: the chat time and
    /// unread stay. `read_until` is the newest message the read saw. The line is stored only when
    /// that read reaches the chat's last message, the line is not newer than it, and no newer line
    /// is stored. Returns whether the row changed.
    pub fn fill_chat_line(
        &self,
        chat_id: &str,
        read_until: DateTime<Utc>,
        line_at: DateTime<Utc>,
        preview: &ChatPreview<'_>,
    ) -> Result<bool> {
        let connection = self.lock()?;
        let changed = connection.execute(
            "UPDATE chats SET preview_at = ?2, last_message_preview = ?3, last_message_sender_id = ?4,
                last_message_sender_name = ?5, last_message_deleted = ?6
             WHERE id = ?1
               AND (last_message_at IS NULL OR (last_message_at <= ?7 AND ?2 <= last_message_at))
               AND (preview_at IS NULL OR preview_at <= ?2)
               AND (preview_at IS NOT ?2 OR last_message_preview IS NOT ?3 OR last_message_sender_id IS NOT ?4
                    OR last_message_sender_name IS NOT ?5 OR last_message_deleted IS NOT ?6)",
            params![
                chat_id,
                to_millis(line_at),
                preview.text,
                preview.sender_id,
                preview.sender_name,
                preview.deleted,
                to_millis(read_until)
            ],
        )?;
        Ok(changed > 0)
    }

    pub fn touch_chat_time(&self, chat_id: &str, at: DateTime<Utc>) -> Result<bool> {
        let connection = self.lock()?;
        let changed = connection.execute(
            "UPDATE chats SET last_message_at = ?2
             WHERE id = ?1 AND (last_message_at IS NULL OR last_message_at < ?2)",
            params![chat_id, to_millis(at)],
        )?;
        Ok(changed > 0)
    }

    pub fn recent_chats(&self, limit: usize) -> Result<Vec<ChatRecord>> {
        let connection = self.read()?;
        let mut statement = connection.prepare_cached(&format!(
            "SELECT {CHAT_COLUMNS} FROM chats ORDER BY last_message_at DESC, id LIMIT ?1"
        ))?;
        let mut chats = statement
            .query_map([limit as i64], chat_from_row)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        load_members(&connection, &mut chats)?;
        Ok(chats)
    }

    pub fn chat(&self, chat_id: &str) -> Result<Option<ChatRecord>> {
        let connection = self.read()?;
        read_chat(&connection, chat_id)
    }
}

fn read_chat(connection: &rusqlite::Connection, chat_id: &str) -> Result<Option<ChatRecord>> {
    let mut statement =
        connection.prepare_cached(&format!("SELECT {CHAT_COLUMNS} FROM chats WHERE id = ?1"))?;
    let mut chats = statement
        .query_map([chat_id], chat_from_row)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    load_members(connection, &mut chats)?;
    Ok(chats.pop())
}

fn chat_from_row(row: &Row<'_>) -> rusqlite::Result<ChatRecord> {
    Ok(ChatRecord {
        id: row.get(0)?,
        kind: row.get(1)?,
        title: row.get(2)?,
        member_summary: row.get(3)?,
        last_message_at: optional_from_millis(row.get(4)?),
        last_read_at: optional_from_millis(row.get(5)?),
        unread: row.get(6)?,
        members: Vec::new(),
        bots: Vec::new(),
        last_message_preview: row.get(7)?,
        last_message_sender_id: row.get(8)?,
        last_message_sender_name: resolved_name(row.get(9)?),
        last_message_deleted: row.get(10)?,
        muted: row.get(11)?,
        preview_at: optional_from_millis(row.get(12)?),
        picture_url: row.get(13)?,
        picture_known: false,
        threaded: row.get(14)?,
        request: row.get(15)?,
        writing: row
            .get::<_, Option<String>>(16)?
            .and_then(|key| ChatWriting::from_key(&key)),
        meeting_answer: row
            .get::<_, Option<String>>(17)?
            .and_then(|key| MeetingAnswer::from_key(&key)),
        read_from_server: false,
        marked_unread: false,
        mark_changed_at: None,
        last_event_system: false,
        keeps_stored_preview: false,
        without_last_message: false,
        keeps_stored_time: false,
    })
}

fn load_members(connection: &rusqlite::Connection, chats: &mut [ChatRecord]) -> Result<()> {
    if chats.is_empty() {
        return Ok(());
    }
    if chats.len() == 1 {
        let mut statement = connection.prepare_cached(
            "SELECT user_id, display_name FROM chat_members WHERE chat_id = ?1 ORDER BY position",
        )?;
        let rows = statement
            .query_map([&chats[0].id], |row| {
                Ok(MemberRecord {
                    user_id: row.get(0)?,
                    display_name: row.get(1)?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        split_bots(&mut chats[0], rows);
        return Ok(());
    }
    let ids: Vec<&str> = chats.iter().map(|chat| chat.id.as_str()).collect();
    let ids_json = serde_json::to_string(&ids).unwrap_or_else(|_| "[]".to_owned());
    let mut statement = connection.prepare_cached(
        "SELECT chat_id, user_id, display_name FROM chat_members
         WHERE chat_id IN (SELECT value FROM json_each(?1))
         ORDER BY chat_id, position",
    )?;
    let mut by_chat: HashMap<String, Vec<MemberRecord>> = HashMap::with_capacity(chats.len());
    let rows = statement.query_map([ids_json], |row| {
        Ok((
            row.get::<_, String>(0)?,
            MemberRecord {
                user_id: row.get(1)?,
                display_name: row.get(2)?,
            },
        ))
    })?;
    for row in rows {
        let (chat_id, member) = row?;
        by_chat.entry(chat_id).or_default().push(member);
    }
    for chat in chats {
        if let Some(members) = by_chat.remove(&chat.id) {
            split_bots(chat, members);
        }
    }
    Ok(())
}

/// Bots stored beside the people go back to their own list. A 1:1 bot chat
/// keeps its bot among the members, as it was stored before the split.
fn split_bots(chat: &mut ChatRecord, rows: Vec<MemberRecord>) {
    if chat.kind.eq_ignore_ascii_case("oneOnOne") {
        chat.members = rows;
        return;
    }
    let (bots, people): (Vec<_>, Vec<_>) = rows.into_iter().partition(|member| member.is_bot());
    chat.members = people;
    chat.bots = bots;
}
