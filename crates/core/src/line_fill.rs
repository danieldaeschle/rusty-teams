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
/// Pages of a chat's newest messages a departure check reads at most: enough to pass a burst of
/// departures, such as people removed together, to the message before them.
const DEPARTURE_PAGES: usize = 3;
/// A read that failed is tried once more, on a later run.
const MAX_TRIES: u8 = 2;
/// The chats asked for, kept in the account's local database so a restart does not ask again.
const META_LINES_ASKED: &str = "chat_lines_asked";
/// Per chat, the listed departure whose check for an earlier message failed, and how often; kept
/// like the lines asked, so a restart does not give a failing check new tries.
const META_DEPARTURES_TRIED: &str = "chat_departures_tried";

/// The listed last message a chat's line was asked from the server for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
struct LineAsked {
    listed_at: DateTime<Utc>,
    tries: u8,
    failed: bool,
}

type LinesAsked = HashMap<String, LineAsked>;
type DeparturesTried = HashMap<String, (DateTime<Utc>, u8)>;

impl<R: Remote> SyncEngine<R> {
    /// Listed chats whose line was never known (a call or an event last, a body the listing cannot
    /// read, never opened) get it from their newest messages without being opened: first from the
    /// cache, else from one page of the newest messages, one chat at a time with `pause` after each
    /// page. Only chats in the first [`TOP_ROWS`] rows of the chat list, at most
    /// [`MAX_CHATS_PER_RUN`] per run. Only the line is written: chat time and unread stay as the
    /// listing set them. Each chat is asked from the server once per listed last message (a failed
    /// read once more on a later run), and that is stored, so a restart does not ask again. Only
    /// one run at a time; it stops at the first failed read and when `live` says the session is
    /// gone. Chats listed with a new departure or rename are checked first
    /// ([`Self::check_departed_chats`]).
    pub async fn fill_unknown_lines(&self, pause: Duration, live: impl Fn() -> bool) {
        if self.line_fill_running.swap(true, Ordering::SeqCst) {
            return;
        }
        let _run = FillRun(&self.line_fill_running);
        if !self.check_departed_chats(pause, &live).await {
            return;
        }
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

    /// A listed departure or rename keeps the chat at its stored time, but a message sent before
    /// it while the app was not listening is not stored: the listing names only the event. Each
    /// such chat's newest messages are read once from the server, and the newest message that
    /// moves the chat sets its time, and its line once the read reaches it. At most
    /// [`MAX_CHATS_PER_RUN`] per run; a check is stored once done, so a restart does not ask
    /// again, and a failed read, also one only for the line, is tried once more on a later run.
    /// False when the session is gone.
    async fn check_departed_chats(&self, pause: Duration, live: &impl Fn() -> bool) -> bool {
        let pending = match self.store.chats_with_unchecked_departure(MAX_CHATS_PER_RUN) {
            Ok(pending) => pending,
            Err(error) => {
                self.report(format!("chat list departures not read: {error}"));
                return true;
            }
        };
        for (chat_id, listed_at) in pending {
            if !live() {
                return false;
            }
            let checked = self.check_departed_chat(&chat_id, listed_at, live).await;
            if !live() {
                return false;
            }
            match checked {
                Ok(DepartureChecked {
                    filled:
                        Filled {
                            asked_server,
                            changed,
                        },
                    line_failed,
                }) => {
                    if changed {
                        let _ = self.events.send(CoreEvent::SidebarChanged);
                    }
                    // The time is written, the line is read again on a later run.
                    if let Some(error) = line_failed {
                        self.report(format!("chat list line not checked: {error}"));
                        self.departure_failed(&chat_id, listed_at);
                        return true;
                    }
                    self.departure_tries_forgotten(&chat_id);
                    if let Err(error) = self.store.set_departure_checked(&chat_id, listed_at) {
                        self.report(format!("chat list departure check not saved: {error}"));
                    }
                    if asked_server {
                        tokio::time::sleep(pause).await;
                    }
                }
                Err(error) => {
                    self.report(format!("chat list time not checked: {error}"));
                    self.departure_failed(&chat_id, listed_at);
                    return true;
                }
            }
        }
        true
    }

    /// A failed check of the departure listed at `listed_at`: tried once more on a later run,
    /// then given up, so a chat that cannot be read holds up the others for two runs at most. The
    /// departure checks stop for this run, as the line fill stops at a failed read; the unknown
    /// lines still get their turn, so they may ask the same server.
    fn departure_failed(&self, chat_id: &str, listed_at: DateTime<Utc>) {
        let tries = {
            let _guard = self.departure_tries_lock.lock().unwrap();
            let mut tried: DeparturesTried =
                self.stored_json(META_DEPARTURES_TRIED, "departures tried");
            let entry = tried.entry(chat_id.to_owned()).or_insert((listed_at, 0));
            if entry.0 != listed_at {
                *entry = (listed_at, 0);
            }
            entry.1 += 1;
            let tries = entry.1;
            if tries >= MAX_TRIES {
                tried.remove(chat_id);
            }
            self.store_json(META_DEPARTURES_TRIED, "departures tried", &tried);
            tries
        };
        if tries >= MAX_TRIES
            && let Err(error) = self.store.set_departure_checked(chat_id, listed_at)
        {
            self.report(format!("chat list departure check not saved: {error}"));
        }
    }

    /// A departure check that went through: its failed tries no longer count.
    fn departure_tries_forgotten(&self, chat_id: &str) {
        let _guard = self.departure_tries_lock.lock().unwrap();
        let mut tried: DeparturesTried =
            self.stored_json(META_DEPARTURES_TRIED, "departures tried");
        if tried.remove(chat_id).is_some() {
            self.store_json(META_DEPARTURES_TRIED, "departures tried", &tried);
        }
    }

    /// Read only, as a line fill: the chat's own sync starts from its stored state. The server,
    /// not the cache: a sync can have cached only the newest page, the departures, and left the
    /// message on the next one.
    async fn check_departed_chat(
        &self,
        chat_id: &str,
        listed_at: DateTime<Utc>,
        live: &impl Fn() -> bool,
    ) -> crate::error::Result<DepartureChecked> {
        let unchanged = |asked_server| DepartureChecked {
            filled: Filled {
                asked_server,
                changed: false,
            },
            line_failed: None,
        };
        let Some(stored_at) = self
            .store
            .chat(chat_id)?
            .and_then(|chat| chat.last_message_at)
        else {
            return Ok(unchanged(false));
        };
        if stored_at >= listed_at {
            return Ok(unchanged(false));
        }
        let mut records = Vec::new();
        let mut older = None;
        // A stored line stands against any older one (`Store::fill_chat_line`).
        let stored_line = self.store.chat(chat_id)?.and_then(|chat| chat.preview_at);
        let mut reached: Option<DateTime<Utc>> = None;
        let mut covered = false;
        let mut line_covered = false;
        let mut line_failed = None;
        for _ in 0..DEPARTURE_PAGES {
            let page = match self
                .remote
                .chat_messages(chat_id, older.as_deref(), self.config.page_size)
                .await
            {
                Ok(page) => page,
                // A page read only for the line: what the pages before it covered stands, and the
                // line is read again on a later run.
                Err(error) if covered && live() => {
                    line_failed = Some(error);
                    break;
                }
                Err(error) => return Err(error),
            };
            // Signed out or switched while the page loaded: nothing is written.
            if !live() {
                return Ok(unchanged(true));
            }
            let read: Vec<_> = page
                .items
                .iter()
                .filter_map(|message| message_record(chat_id, message))
                .collect();
            let covered_from = page
                .oldest_at
                .or_else(|| read.iter().map(|record| record.created_at).min());
            records.extend(read);
            // A page without times keeps what the pages before it covered.
            if let Some(from) = covered_from {
                reached = Some(reached.map_or(from, |at| at.min(from)));
            }
            // Every message that arrived at or after `covered_from` is read. Pages list by last
            // change, so an edited older message can come before a newer one: the read goes on
            // until it covers the newest line after the stored time, or the stored time itself.
            let needed = newest_line(&records, stored_at, listed_at).unwrap_or(stored_at);
            // The last page, unless older history waits behind a link this client does not follow.
            let last = page.next_link.is_none() && !page.older_unfollowed;
            let reaches = |at: DateTime<Utc>| last || reached.is_some_and(|from| from <= at);
            covered = reaches(needed);
            // The line is the newest message up to the chat's time, which can be older than the
            // time: a newer one waits on the next page until the read reaches the line itself,
            // or the stored line, which nothing older replaces.
            line_covered = line_at(&records, stored_at, listed_at)
                .max(stored_line)
                .is_some_and(reaches);
            match page.next_link {
                Some(link) if !(covered && line_covered) => older = Some(link),
                _ => break,
            }
        }
        // Only from a read that covers the line: past the last page read, a newer message can
        // wait, and an older one edited lately can come first. A read that does not cover it
        // keeps the chat as it is, as a departure does.
        if !covered {
            return Ok(unchanged(true));
        }
        // Cleared, removed or listed anew while the pages loaded: the read is of a chat that is no
        // longer there as it was, and a row made again since must not get its old messages.
        let still_listed = self
            .store
            .chat_listed_departures(&[chat_id.to_owned()])?
            .get(chat_id)
            .copied()
            .flatten()
            == Some(listed_at);
        // The check and the writes below are separate store calls with no wait between them; a
        // clear and a new listing of the same departure in that moment are not guarded against.
        if !still_listed {
            return Ok(unchanged(true));
        }
        let raised = match newest_missed(&records, stored_at, listed_at) {
            // A chat at the departure's own time is not checked again, so the retry for the line
            // needs it a millisecond earlier; that run gives it the full time.
            Some(missed) if line_failed.is_some() => self.store.touch_chat_time(
                chat_id,
                missed.min(listed_at - chrono::Duration::milliseconds(1)),
            )?,
            Some(missed) => self.store.touch_chat_time(chat_id, missed)?,
            None => false,
        };
        // Written also when the time is not raised: when an earlier try raised it and failed
        // before the line, the retry writes it. A read that did not reach the line within its
        // pages leaves the stored line, as a departure does, until the chat is opened.
        let line = if line_covered {
            match self.store_line(chat_id, &records, None) {
                Ok(line) => line,
                // The raised time is stored: the list shows it although the line failed.
                Err(error) => {
                    if raised {
                        let _ = self.events.send(CoreEvent::SidebarChanged);
                    }
                    return Err(error);
                }
            }
        } else {
            false
        };
        Ok(DepartureChecked {
            filled: Filled {
                asked_server: true,
                changed: raised || line,
            },
            line_failed,
        })
    }

    fn lines_asked(&self) -> LinesAsked {
        self.stored_json(META_LINES_ASKED, "lines asked")
    }

    fn save_lines_asked(&self, asked: &LinesAsked) {
        self.store_json(META_LINES_ASKED, "lines asked", asked);
    }

    /// The line fill's state kept under `key`; `what` names it in a report.
    fn stored_json<T: serde::de::DeserializeOwned + Default>(&self, key: &str, what: &str) -> T {
        match self.store.meta(key) {
            Ok(Some(json)) => serde_json::from_str(&json).unwrap_or_default(),
            Ok(None) => T::default(),
            Err(error) => {
                self.report(format!("chat list {what} not read: {error}"));
                T::default()
            }
        }
    }

    fn store_json<T: Serialize>(&self, key: &str, what: &str, value: &T) {
        let saved = serde_json::to_string(value)
            .map_err(|error| error.to_string())
            .and_then(|json| {
                self.store
                    .set_meta(key, &json)
                    .map_err(|error| error.to_string())
            });
        if let Err(error) = saved {
            self.report(format!("chat list {what} not saved: {error}"));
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
        // The service still lists the messages of a removed history.
        let cleared_until = self.store.history_cleared_until(chat_id)?;
        // In whole milliseconds, as the store keeps the chat's time: a message read with a finer
        // time is still the one that set it.
        let line = records
            .iter()
            .filter(|record| {
                cleared_until.is_none_or(|until| record.created_at.timestamp_millis() > until)
            })
            .filter(|record| {
                chat.last_message_at.is_none_or(|last_message_at| {
                    record.created_at.timestamp_millis() <= last_message_at.timestamp_millis()
                })
            })
            .filter(|record| moves_the_chat(record) && !keeps_previous_line(record))
            // A message edited between two pages can be read twice: the newer copy, as
            // `MessageRecord::newer_than` picks it.
            .max_by_key(|record| (record.created_at, record.deleted, record.edited_at));
        let Some(line) = line else {
            return Ok(false);
        };
        // A sync can store an edit or a deletion of the message while the read waits for the
        // server: the newer copy gives the line, which `fill_chat_line` takes at an equal time.
        let stored = self
            .store
            .messages_by_id(chat_id, std::slice::from_ref(&line.message_id))?;
        let line = stored
            .get(&line.message_id)
            .filter(|stored| stored.newer_than(line))
            .unwrap_or(line);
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

/// The newest message in `records` after `stored_at`, up to the listed departure at `listed_at`,
/// that moves the chat.
fn newest_missed(
    records: &[MessageRecord],
    stored_at: DateTime<Utc>,
    listed_at: DateTime<Utc>,
) -> Option<DateTime<Utc>> {
    missed(records, stored_at, listed_at)
        .map(|record| record.created_at)
        .max()
}

/// The time of the newest message in `records` after `stored_at`, up to `listed_at`, that gives
/// the chat its line. Calls move the chat but keep the line before them.
fn newest_line(
    records: &[MessageRecord],
    stored_at: DateTime<Utc>,
    listed_at: DateTime<Utc>,
) -> Option<DateTime<Utc>> {
    missed(records, stored_at, listed_at)
        .filter(|record| !keeps_previous_line(record))
        .map(|record| record.created_at)
        .max()
}

/// The time of the message that gives the chat its line once `records` raised its time: the
/// newest one up to that time that moves the chat and is no call.
fn line_at(
    records: &[MessageRecord],
    stored_at: DateTime<Utc>,
    listed_at: DateTime<Utc>,
) -> Option<DateTime<Utc>> {
    let time = newest_missed(records, stored_at, listed_at)
        .map_or(stored_at, |missed| missed.max(stored_at));
    records
        .iter()
        .filter(|record| record.created_at <= time)
        .filter(|record| moves_the_chat(record) && !keeps_previous_line(record))
        .map(|record| record.created_at)
        .max()
}

fn missed(
    records: &[MessageRecord],
    stored_at: DateTime<Utc>,
    listed_at: DateTime<Utc>,
) -> impl Iterator<Item = &MessageRecord> {
    records
        .iter()
        .filter(move |record| record.created_at > stored_at && record.created_at <= listed_at)
        .filter(|record| moves_the_chat(record))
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

/// What a departure check did. `line_failed`: the time is written, but a page read only for the
/// line failed, so the check is tried again.
struct DepartureChecked {
    filled: Filled,
    line_failed: Option<crate::error::Error>,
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
