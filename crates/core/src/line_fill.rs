use std::collections::HashSet;
use std::sync::atomic::Ordering;
use std::time::Duration;

use crate::engine::SyncEngine;
use crate::events::CoreEvent;
use crate::mapping::message_record;
use crate::remote::Remote;
use crate::scheduled::NOTES_CHAT_ID;

/// Only the newest chats with an unknown line are looked up: the rows a user sees at start.
const MAX_CHATS_PER_RUN: usize = 20;
/// Cached messages read before asking the server: enough to pass a few events after the last line.
const CACHED_MESSAGES: usize = 20;

impl<R: Remote> SyncEngine<R> {
    /// Listed chats whose line was never known (a call or an event last, a body the listing cannot
    /// read, never opened) get it from their newest messages without being opened: first from the
    /// cache, else from one page of the newest messages, one chat at a time with `pause` between.
    /// Each chat is asked at most once per session; one whose newest page has no line is marked as
    /// having none. Only one run at a time.
    pub async fn fill_unknown_lines(&self, pause: Duration) {
        if self.line_fill_running.swap(true, Ordering::SeqCst) {
            return;
        }
        let chat_ids = self.chats_to_fill();
        for chat_id in &chat_ids {
            let asked_server = match self.fill_line(chat_id).await {
                Ok(asked_server) => asked_server,
                Err(error) => {
                    self.report(format!("chat list line not loaded: {error}"));
                    true
                }
            };
            self.lines_loading.lock().unwrap().remove(chat_id);
            let _ = self.events.send(CoreEvent::SidebarChanged);
            if asked_server {
                tokio::time::sleep(pause).await;
            }
        }
        self.line_fill_running.store(false, Ordering::SeqCst);
    }

    /// Chats whose line is being looked up now, for a loading placeholder in the chat list.
    pub fn lines_loading(&self) -> HashSet<String> {
        self.lines_loading.lock().unwrap().clone()
    }

    fn chats_to_fill(&self) -> Vec<String> {
        let unknown = match self.store.chats_with_unknown_line(MAX_CHATS_PER_RUN) {
            Ok(unknown) => unknown,
            Err(error) => {
                self.report(format!("chat list lines not read: {error}"));
                return Vec::new();
            }
        };
        // Only the newest unknown lines: a chat asked before stays in that window until it has a
        // line, so older chats are never walked through one run after another.
        let chat_ids: Vec<String> = {
            let mut asked = self.lines_asked.lock().unwrap();
            unknown
                .into_iter()
                .filter(|chat_id| chat_id != NOTES_CHAT_ID && asked.insert(chat_id.clone()))
                .collect()
        };
        if !chat_ids.is_empty() {
            self.lines_loading
                .lock()
                .unwrap()
                .extend(chat_ids.iter().cloned());
            let _ = self.events.send(CoreEvent::SidebarChanged);
        }
        chat_ids
    }

    /// Returns whether the server was asked.
    async fn fill_line(&self, chat_id: &str) -> crate::error::Result<bool> {
        self.fill_line_from_cache(chat_id)?;
        if self.line_known(chat_id)? {
            return Ok(false);
        }
        // Read only: the page is not stored, so the chat's own sync state and unread stay as they are.
        let page = self
            .remote
            .chat_messages(chat_id, None, self.config.page_size)
            .await?;
        let records: Vec<_> = page
            .items
            .iter()
            .filter_map(|message| message_record(chat_id, message))
            .collect();
        self.update_chat_preview(&records, true)?;
        if !self.line_known(chat_id)? {
            self.store.mark_chat_line_empty(chat_id)?;
        }
        Ok(true)
    }

    /// Fills a line never known from the cached messages, but only when the cache reaches the chat's
    /// last message: a cache from an earlier visit would give an older line than the opened chat.
    pub(crate) fn fill_line_from_cache(&self, chat_id: &str) -> crate::error::Result<()> {
        let Some(chat) = self.store.chat(chat_id)? else {
            return Ok(());
        };
        let cached = self.store.messages(chat_id, None, CACHED_MESSAGES)?;
        let newest = cached.iter().map(|record| record.created_at).max();
        let reaches_last = newest.is_some_and(|newest| {
            chat.last_message_at
                .is_none_or(|last_message_at| newest >= last_message_at)
        });
        if reaches_last {
            self.update_chat_preview(&cached, true)?;
        }
        Ok(())
    }

    fn line_known(&self, chat_id: &str) -> crate::error::Result<bool> {
        Ok(self.store.chat(chat_id)?.is_none_or(|chat| {
            chat.preview_at.is_some()
                || chat.last_message_preview.is_some()
                || chat.last_message_deleted
        }))
    }
}
