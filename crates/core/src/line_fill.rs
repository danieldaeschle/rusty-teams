use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use store::MessageRecord;

use crate::engine::SyncEngine;
use crate::events::CoreEvent;
use crate::mapping::message_record;
use crate::preview::{OwnedPreview, keeps_previous_line, moves_the_chat};
use crate::remote::Remote;
use crate::scheduled::NOTES_CHAT_ID;

/// Only chats in the first rows of the chat list are looked up: about the rows visible at start,
/// so old meeting chats far down the list cost nothing.
pub(crate) const TOP_ROWS: usize = 50;
/// Chats looked up in one run, newest first.
const MAX_CHATS_PER_RUN: usize = 20;
/// Cached messages read before asking the server: enough to pass a few events after the last line.
const CACHED_MESSAGES: usize = 20;
/// A read that failed is tried once more, on a later run.
const MAX_TRIES: u8 = 2;
/// The chats asked for, kept in the account's local database so a restart does not ask again.
const META_LINES_ASKED: &str = "chat_lines_asked";

/// The listed last message a chat's line was asked from the server for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
struct LineAsked {
    listed_at: DateTime<Utc>,
    tries: u8,
    failed: bool,
}

type LinesAsked = HashMap<String, LineAsked>;

impl<R: Remote> SyncEngine<R> {
    /// Listed chats whose line was never known (a call or an event last, a body the listing cannot
    /// read, never opened) get it from their newest messages without being opened: first from the
    /// cache, else from one page of the newest messages, one chat at a time with `pause` after each
    /// page. Only chats in the first [`TOP_ROWS`] rows of the chat list, at most
    /// [`MAX_CHATS_PER_RUN`] per run. Only the line is written: chat time and unread stay as the
    /// listing set them. Each chat is asked from the server once per listed last message (a failed
    /// read once more on a later run), and that is stored, so a restart does not ask again. Only
    /// one run at a time; it stops at the first failed read and when `live` says the session is
    /// gone.
    pub async fn fill_unknown_lines(&self, pause: Duration, live: impl Fn() -> bool) {
        if self.line_fill_running.swap(true, Ordering::SeqCst) {
            return;
        }
        let _run = FillRun(&self.line_fill_running);
        let unknown = match self.store.chats_with_unknown_line(TOP_ROWS) {
            Ok(unknown) => unknown,
            Err(error) => {
                self.report(format!("chat list lines not read: {error}"));
                return;
            }
        };
        let mut asked = self.lines_asked();
        // Chats that left the first rows or got their line are forgotten.
        asked.retain(|chat_id, _| unknown.iter().any(|(id, _)| id == chat_id));
        // Chats already asked are skipped before the limit, so each run takes the next newest
        // unknown lines until every unknown line in the first rows was asked once.
        for (chat_id, listed_at) in pick(&unknown, &asked, MAX_CHATS_PER_RUN) {
            if !live() {
                return;
            }
            match self.fill_line(&chat_id, listed_at, &mut asked, &live).await {
                Ok(Filled {
                    asked_server,
                    changed,
                }) => {
                    // The line shows as soon as it is known.
                    if changed {
                        let _ = self.events.send(CoreEvent::SidebarChanged);
                    }
                    if asked_server {
                        tokio::time::sleep(pause).await;
                    }
                }
                Err(error) => {
                    // A throttled or failing server is not asked for the next chats in this run.
                    self.report(format!("chat list line not loaded: {error}"));
                    if let Some(entry) = asked.get_mut(&chat_id) {
                        entry.failed = true;
                    }
                    self.save_lines_asked(&asked);
                    return;
                }
            }
        }
    }

    fn lines_asked(&self) -> LinesAsked {
        match self.store.meta(META_LINES_ASKED) {
            Ok(Some(json)) => serde_json::from_str(&json).unwrap_or_default(),
            Ok(None) => LinesAsked::new(),
            Err(error) => {
                self.report(format!("chat list lines asked not read: {error}"));
                LinesAsked::new()
            }
        }
    }

    fn save_lines_asked(&self, asked: &LinesAsked) {
        let saved = serde_json::to_string(asked)
            .map_err(|error| error.to_string())
            .and_then(|json| {
                self.store
                    .set_meta(META_LINES_ASKED, &json)
                    .map_err(|error| error.to_string())
            });
        if let Err(error) = saved {
            self.report(format!("chat list lines asked not saved: {error}"));
        }
    }

    async fn fill_line(
        &self,
        chat_id: &str,
        listed_at: DateTime<Utc>,
        asked: &mut LinesAsked,
        live: &impl Fn() -> bool,
    ) -> crate::error::Result<Filled> {
        if self.fill_line_from_cache(chat_id)? {
            return Ok(Filled {
                asked_server: false,
                changed: true,
            });
        }
        if self.line_known(chat_id)? {
            return Ok(Filled {
                asked_server: false,
                changed: false,
            });
        }
        // Stored before the request, so a restart while it runs does not ask again.
        if let Some(next) = next_ask(asked.get(chat_id), listed_at) {
            asked.insert(chat_id.to_owned(), next);
        }
        self.save_lines_asked(asked);
        // Read only: the page is not stored, so the chat's own sync state and unread stay as they are.
        let page = self
            .remote
            .chat_messages(chat_id, None, self.config.page_size)
            .await?;
        // Signed out or switched while the page loaded: nothing is written, and the next session of
        // this account tries the chat once more.
        if !live() {
            if let Some(entry) = asked.get_mut(chat_id) {
                entry.failed = true;
            }
            self.save_lines_asked(asked);
            return Ok(Filled {
                asked_server: true,
                changed: false,
            });
        }
        // An empty page is not stored as "known empty": it may be a passing error or history the
        // account cannot see, and a stored empty line would hide the real line until a newer message
        // is listed. A page of only calls or departures has no line yet either. In both cases the
        // line stays unknown (and asked), and the row shows nothing until the chat opens.
        let records: Vec<_> = page
            .items
            .iter()
            .filter_map(|message| message_record(chat_id, message))
            .collect();
        let changed = self.store_line(chat_id, &records, None)?;
        Ok(Filled {
            asked_server: true,
            changed,
        })
    }

    /// Fills a line never known from the cached messages, when they hold the chat's newest messages:
    /// the sync boundary (`newest_seen`) or the newest cached row reaches the chat's last message. A
    /// cache from an earlier visit, a window around an older message or older pages would give an
    /// older line than the opened chat.
    pub(crate) fn fill_line_from_cache(&self, chat_id: &str) -> crate::error::Result<bool> {
        let cached = self.store.messages(chat_id, None, CACHED_MESSAGES)?;
        let newest_seen = self
            .store
            .sync_state(chat_id)?
            .and_then(|state| state.newest_seen);
        self.store_line(chat_id, &cached, newest_seen)
    }

    /// Writes only the line of the newest message in `records` that has one and is not newer than
    /// the chat's last message. `seen_until`: where a sync read the chat's newest messages, when
    /// `records` are the top of that read. The store keeps the line only when `records` or
    /// `seen_until` reach that last message and no newer line is stored. Returns whether the row
    /// changed.
    fn store_line(
        &self,
        chat_id: &str,
        records: &[MessageRecord],
        seen_until: Option<DateTime<Utc>>,
    ) -> crate::error::Result<bool> {
        let Some(read_until) = records.iter().map(|record| record.created_at).max() else {
            return Ok(false);
        };
        let read_until = seen_until.map_or(read_until, |seen| seen.max(read_until));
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
/// for that message yet, or whose one read failed and has a retry left.
fn pick(
    unknown: &[(String, DateTime<Utc>)],
    asked: &LinesAsked,
    limit: usize,
) -> Vec<(String, DateTime<Utc>)> {
    unknown
        .iter()
        .filter(|(chat_id, listed_at)| {
            chat_id != NOTES_CHAT_ID && next_ask(asked.get(chat_id), *listed_at).is_some()
        })
        .take(limit)
        .cloned()
        .collect()
}

/// What a chat's next server read for `listed_at` records, or `None` when it must not be asked.
fn next_ask(before: Option<&LineAsked>, listed_at: DateTime<Utc>) -> Option<LineAsked> {
    match before {
        Some(before) if before.listed_at == listed_at => {
            (before.failed && before.tries < MAX_TRIES).then_some(LineAsked {
                tries: before.tries + 1,
                failed: false,
                ..*before
            })
        }
        _ => Some(LineAsked {
            listed_at,
            tries: 1,
            failed: false,
        }),
    }
}

/// What one chat's lookup did.
struct Filled {
    asked_server: bool,
    changed: bool,
}

/// Lets the next sync start a run however this one ends (done, stopped, or a panic).
struct FillRun<'a>(&'a AtomicBool);

impl Drop for FillRun<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::SeqCst);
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

    /// Picks like a run and records every picked chat as asked.
    fn pick_and_ask(
        unknown: &[(String, DateTime<Utc>)],
        asked: &mut LinesAsked,
        limit: usize,
    ) -> Vec<String> {
        let picked = pick(unknown, asked, limit);
        for (chat_id, listed_at) in &picked {
            let next = next_ask(asked.get(chat_id), *listed_at).unwrap();
            asked.insert(chat_id.clone(), next);
        }
        picked.into_iter().map(|(chat_id, _)| chat_id).collect()
    }

    #[test]
    fn chats_asked_before_leave_the_window_to_the_next_ones() {
        let mut asked = HashMap::new();
        let chats = [("a", 9), ("b", 8), ("c", 7), (NOTES_CHAT_ID, 6), ("d", 5)];
        assert_eq!(pick_and_ask(&unknown(&chats), &mut asked, 2), ["a", "b"]);
        assert_eq!(pick_and_ask(&unknown(&chats), &mut asked, 2), ["c", "d"]);
        assert!(pick_and_ask(&unknown(&chats), &mut asked, 2).is_empty());
    }

    #[test]
    fn a_newer_listed_message_is_asked_again_once() {
        let mut asked = HashMap::new();
        assert_eq!(pick_and_ask(&unknown(&[("a", 5)]), &mut asked, 20), ["a"]);
        assert!(pick_and_ask(&unknown(&[("a", 5)]), &mut asked, 20).is_empty());
        assert_eq!(pick_and_ask(&unknown(&[("a", 9)]), &mut asked, 20), ["a"]);
        assert!(pick_and_ask(&unknown(&[("a", 9)]), &mut asked, 20).is_empty());
    }

    #[test]
    fn a_failed_read_is_retried_once_on_a_later_run() {
        let mut asked = HashMap::new();
        let chats = unknown(&[("a", 5)]);
        assert_eq!(pick_and_ask(&chats, &mut asked, 20), ["a"]);
        asked.get_mut("a").unwrap().failed = true;
        assert_eq!(pick_and_ask(&chats, &mut asked, 20), ["a"]);
        asked.get_mut("a").unwrap().failed = true;
        assert!(pick_and_ask(&chats, &mut asked, 20).is_empty());
    }

    #[test]
    fn a_run_that_ends_early_can_start_again() {
        let running = AtomicBool::new(true);
        drop(FillRun(&running));
        assert!(!running.load(Ordering::SeqCst));
    }
}
