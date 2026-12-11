use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};
use store::MessageRecord;
use tokio::sync::broadcast;

use crate::engine::SyncEngine;
use crate::events::CoreEvent;
use crate::mapping::message_record;
use crate::preview::{OwnedPreview, keeps_previous_line, moves_the_chat};
use crate::remote::Remote;
use crate::scheduled::NOTES_CHAT_ID;

/// Chats looked up in one run, newest first: about the rows a user sees at start.
const MAX_CHATS_PER_RUN: usize = 20;
/// Cached messages read before asking the server: enough to pass a few events after the last line.
const CACHED_MESSAGES: usize = 20;
/// A read that failed is tried once more, on a later run.
const MAX_TRIES: u8 = 2;
/// During a run the chat list is told about filled lines at most this often, and once at its end.
const ANNOUNCE_GAP: Duration = Duration::from_secs(2);

/// The listed last message a chat's line was asked for this session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct LineAsked {
    listed_at: DateTime<Utc>,
    tries: u8,
    failed: bool,
}

impl<R: Remote> SyncEngine<R> {
    /// Listed chats whose line was never known (a call or an event last, a body the listing cannot
    /// read, never opened) get it from their newest messages without being opened: first from the
    /// cache, else from one page of the newest messages, one chat at a time with `pause` between.
    /// Only the line is written: chat time and unread stay as the listing set them. Each chat is
    /// asked once per listed last message and session (a failed read once more on a later run).
    /// Only one run at a time; it stops when `live` says the session is gone.
    pub async fn fill_unknown_lines(&self, pause: Duration, live: impl Fn() -> bool) {
        if self.line_fill_running.swap(true, Ordering::SeqCst) {
            return;
        }
        let mut run = FillRun {
            running: &self.line_fill_running,
            loading: &self.lines_loading,
            events: &self.events,
            announce: false,
        };
        let chat_ids = self.chats_to_fill();
        if chat_ids.is_empty() {
            return;
        }
        run.announce = true;
        self.lines_loading
            .lock()
            .unwrap()
            .extend(chat_ids.iter().cloned());
        let _ = self.events.send(CoreEvent::SidebarChanged);
        let mut announced = Instant::now();
        for chat_id in &chat_ids {
            if !live() {
                return;
            }
            let asked_server = match self.fill_line(chat_id).await {
                Ok(asked_server) => asked_server,
                Err(error) => {
                    self.report(format!("chat list line not loaded: {error}"));
                    if let Some(asked) = self.lines_asked.lock().unwrap().get_mut(chat_id) {
                        asked.failed = true;
                    }
                    true
                }
            };
            self.lines_loading.lock().unwrap().remove(chat_id);
            if announced.elapsed() >= ANNOUNCE_GAP {
                let _ = self.events.send(CoreEvent::SidebarChanged);
                announced = Instant::now();
            }
            if asked_server {
                tokio::time::sleep(pause).await;
            }
        }
    }

    /// Chats whose line is being looked up now, for a loading placeholder in the chat list.
    pub fn lines_loading(&self) -> HashSet<String> {
        self.lines_loading.lock().unwrap().clone()
    }

    fn chats_to_fill(&self) -> Vec<String> {
        let unknown = match self.store.chats_with_unknown_line() {
            Ok(unknown) => unknown,
            Err(error) => {
                self.report(format!("chat list lines not read: {error}"));
                return Vec::new();
            }
        };
        // At most one page request per chat and listed last message (two after a failure) for the
        // session. Chats already asked are skipped before the limit, so each run takes the next
        // newest unknown lines: over several syncs this walks on to older chats until every unknown
        // listed line was asked once.
        pick(
            unknown,
            &mut self.lines_asked.lock().unwrap(),
            MAX_CHATS_PER_RUN,
        )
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
        // An empty page is not stored as "known empty": it may be a passing error or history the
        // account cannot see, and a stored empty line would hide the real line until a newer message
        // is listed. The line stays unknown (and asked), so the row shows nothing until the chat opens.
        if page.items.is_empty() {
            return Ok(true);
        }
        let records: Vec<_> = page
            .items
            .iter()
            .filter_map(|message| message_record(chat_id, message))
            .collect();
        // A page of only calls or departures has no line yet: it stays unknown (and asked), as the
        // line before them is older than the page.
        self.store_line(chat_id, &records)?;
        Ok(true)
    }

    /// Fills a line never known from the cached messages, when they reach the chat's last message:
    /// a cache from an earlier visit would give an older line than the opened chat.
    pub(crate) fn fill_line_from_cache(&self, chat_id: &str) -> crate::error::Result<bool> {
        let cached = self.store.messages(chat_id, None, CACHED_MESSAGES)?;
        self.store_line(chat_id, &cached)
    }

    /// Writes only the line of the newest message in `records` that has one and is not newer than
    /// the chat's last message. The store keeps it only when `records` reach that last message and
    /// no newer line is stored. Returns whether the row changed.
    fn store_line(&self, chat_id: &str, records: &[MessageRecord]) -> crate::error::Result<bool> {
        let Some(read_until) = records.iter().map(|record| record.created_at).max() else {
            return Ok(false);
        };
        let Some(chat) = self.store.chat(chat_id)? else {
            return Ok(false);
        };
        let line = records
            .iter()
            .filter(|record| {
                chat.last_message_at
                    .is_none_or(|last_message_at| record.created_at <= last_message_at)
            })
            .filter(|record| moves_the_chat(record) && !keeps_previous_line(record))
            .max_by_key(|record| record.created_at);
        let Some(line) = line else {
            return Ok(false);
        };
        let preview = OwnedPreview::from_record(line);
        Ok(self
            .store
            .fill_chat_line(chat_id, read_until, line.created_at, &preview.as_store())?)
    }

    fn line_known(&self, chat_id: &str) -> crate::error::Result<bool> {
        Ok(self.store.chat(chat_id)?.is_none_or(|chat| {
            chat.preview_at.is_some()
                || chat.last_message_preview.is_some()
                || chat.last_message_deleted
        }))
    }
}

/// Up to `limit` of the `unknown` chats (newest first, with their listed last message) not asked
/// for that message yet, or whose one read failed and has a retry left. Records them as asked.
fn pick(
    unknown: Vec<(String, DateTime<Utc>)>,
    asked: &mut HashMap<String, LineAsked>,
    limit: usize,
) -> Vec<String> {
    let mut picked = Vec::new();
    for (chat_id, listed_at) in unknown {
        if picked.len() == limit {
            break;
        }
        if chat_id == NOTES_CHAT_ID {
            continue;
        }
        let next = match asked.get(&chat_id) {
            Some(before) if before.listed_at == listed_at => {
                if !before.failed || before.tries >= MAX_TRIES {
                    continue;
                }
                LineAsked {
                    tries: before.tries + 1,
                    failed: false,
                    ..*before
                }
            }
            _ => LineAsked {
                listed_at,
                tries: 1,
                failed: false,
            },
        };
        asked.insert(chat_id.clone(), next);
        picked.push(chat_id);
    }
    picked
}

/// Ends a run however it ends (done, stopped, or a panic): no row stays loading, the chat list is
/// told once, and the next sync can start a run.
struct FillRun<'a> {
    running: &'a AtomicBool,
    loading: &'a Mutex<HashSet<String>>,
    events: &'a broadcast::Sender<CoreEvent>,
    announce: bool,
}

impl Drop for FillRun<'_> {
    fn drop(&mut self) {
        self.loading
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clear();
        if self.announce {
            let _ = self.events.send(CoreEvent::SidebarChanged);
        }
        self.running.store(false, Ordering::SeqCst);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    fn at(minute: u32) -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 1, 1, 0, minute, 0).unwrap()
    }

    fn unknown(chats: &[(&str, u32)]) -> Vec<(String, DateTime<Utc>)> {
        chats
            .iter()
            .map(|(id, minute)| ((*id).to_owned(), at(*minute)))
            .collect()
    }

    #[test]
    fn chats_asked_before_leave_the_window_to_the_next_ones() {
        let mut asked = HashMap::new();
        let chats = [("a", 9), ("b", 8), ("c", 7), (NOTES_CHAT_ID, 6), ("d", 5)];
        assert_eq!(pick(unknown(&chats), &mut asked, 2), ["a", "b"]);
        assert_eq!(pick(unknown(&chats), &mut asked, 2), ["c", "d"]);
        assert!(pick(unknown(&chats), &mut asked, 2).is_empty());
    }

    #[test]
    fn a_newer_listed_message_is_asked_again_once() {
        let mut asked = HashMap::new();
        assert_eq!(pick(unknown(&[("a", 5)]), &mut asked, 20), ["a"]);
        assert!(pick(unknown(&[("a", 5)]), &mut asked, 20).is_empty());
        assert_eq!(pick(unknown(&[("a", 9)]), &mut asked, 20), ["a"]);
        assert!(pick(unknown(&[("a", 9)]), &mut asked, 20).is_empty());
    }

    #[test]
    fn a_failed_read_is_retried_once_on_a_later_run() {
        let mut asked = HashMap::new();
        let chats = unknown(&[("a", 5)]);
        assert_eq!(pick(chats.clone(), &mut asked, 20), ["a"]);
        asked.get_mut("a").unwrap().failed = true;
        assert_eq!(pick(chats.clone(), &mut asked, 20), ["a"]);
        asked.get_mut("a").unwrap().failed = true;
        assert!(pick(chats, &mut asked, 20).is_empty());
    }

    #[test]
    fn a_run_that_ends_early_leaves_nothing_loading_and_can_start_again() {
        let running = AtomicBool::new(true);
        let loading = Mutex::new(HashSet::from(["a".to_owned()]));
        let (events, mut receiver) = broadcast::channel(4);
        drop(FillRun {
            running: &running,
            loading: &loading,
            events: &events,
            announce: true,
        });
        assert!(!running.load(Ordering::SeqCst));
        assert!(loading.lock().unwrap().is_empty());
        assert!(matches!(receiver.try_recv(), Ok(CoreEvent::SidebarChanged)));
        assert!(receiver.try_recv().is_err());
    }
}
