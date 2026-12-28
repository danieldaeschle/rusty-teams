use chrono::{DateTime, Utc};
use store::{ConversationHit, SearchHit};

use crate::engine::{META_USER_ID, SyncEngine};
use crate::error::Result;
use crate::remote::Remote;

impl<R: Remote> SyncEngine<R> {
    /// Newest first, prefix match on every word, `from:name` filters the sender. Snippets mark matches with `HIGHLIGHT_START` / `HIGHLIGHT_END`.
    pub fn search_messages(&self, query: &str, limit: usize) -> Result<Vec<SearchHit>> {
        Ok(self.store.search_messages(query, None, limit)?)
    }

    pub fn search_messages_in(
        &self,
        conversation_id: &str,
        query: &str,
        limit: usize,
    ) -> Result<Vec<SearchHit>> {
        Ok(self
            .store
            .search_messages(query, Some(conversation_id), limit)?)
    }

    pub fn search_conversations(&self, query: &str, limit: usize) -> Result<Vec<ConversationHit>> {
        Ok(self.store.search_conversations(query, limit)?)
    }

    /// First cached message from others after the chat's last read time, `None` for a read chat. Call before `mark_read`.
    pub fn channel_read_until(&self, channel_id: &str) -> Option<DateTime<Utc>> {
        self.store.channel_read_until(channel_id).ok().flatten()
    }

    /// Whether a channel message at `sent_at` was read: by the stored read mark, or by one Teams
    /// accepted from this app that a refresh has yet to store.
    pub fn channel_message_was_read(&self, channel_id: &str, sent_at: DateTime<Utc>) -> bool {
        let accepted = self
            .confirmed_channel_reads
            .lock()
            .unwrap()
            .read_up_to(channel_id);
        self.channel_read_until(channel_id)
            .max(accepted)
            .is_some_and(|read_until| read_until >= sent_at)
    }

    /// Until when a chat was read. `None`: the chat is not known.
    pub fn chat_read_until(&self, chat_id: &str) -> Option<DateTime<Utc>> {
        let chat = self.store.chat(chat_id).ok().flatten()?;
        let my_user_id = self.store.meta(META_USER_ID).ok().flatten();
        let last_is_mine = my_user_id.is_some() && chat.last_message_sender_id == my_user_id;
        // Sending a message reads a chat too, and the stored read time does not say so.
        let sent_at = chat.last_message_at.filter(|_| last_is_mine);
        let never = DateTime::UNIX_EPOCH;
        Some(chat.last_read_at.max(sent_at).unwrap_or(never))
    }

    pub fn first_unread_message_id(&self, conversation_id: &str) -> Option<String> {
        let chat = self
            .store
            .chat(conversation_id)
            .ok()
            .flatten()
            .filter(|chat| chat.unread)?;
        let my_user_id = self
            .store
            .meta(META_USER_ID)
            .ok()
            .flatten()
            .unwrap_or_default();
        self.store
            .first_message_after_from_others(conversation_id, chat.last_read_at, &my_user_id)
            .ok()
            .flatten()
    }
}
