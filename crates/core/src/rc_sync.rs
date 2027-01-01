use std::collections::HashSet;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use chatsvc::FeedFollow;
use store::ThreadStateRecord;

use crate::engine::SyncEngine;
use crate::remote::Remote;

/// A sync of a channel (it was opened, or a message came) reads the list again after this long.
pub(crate) const SYNC_MIN_AGE: Duration = Duration::from_secs(30);

/// A channel marked as being read, until dropped.
pub(crate) struct ReadingChannel<'a> {
    reading: &'a Mutex<HashSet<String>>,
    channel_id: String,
}

impl<'a> ReadingChannel<'a> {
    /// `None` when the channel is being read already.
    pub(crate) fn start(reading: &'a Mutex<HashSet<String>>, channel_id: &str) -> Option<Self> {
        let started = reading
            .lock()
            .is_ok_and(|mut reading| reading.insert(channel_id.to_owned()));
        started.then(|| Self {
            reading,
            channel_id: channel_id.to_owned(),
        })
    }
}

impl Drop for ReadingChannel<'_> {
    fn drop(&mut self) {
        if let Ok(mut reading) = self.reading.lock() {
            reading.remove(&self.channel_id);
        }
    }
}

impl<R: Remote> SyncEngine<R> {
    /// Reads the follow and read state of every thread or post of a channel that changed since the
    /// last read, and stores it. A channel that was read, or tried, less than `min_age` ago is left alone.
    ///
    /// The cursor is the newest change time seen. It moves only after the rows were stored, and not
    /// when the answer held more than one page (the list is newest first, so the part after the
    /// page is the older one the cursor would jump over).
    pub async fn read_thread_states(&self, channel_id: &str, min_age: Duration) {
        // One read of a channel at a time, from the request to the cursor: a slow answer must not
        // be overtaken by a newer one that the older one then overwrites.
        let Some(_reading) = ReadingChannel::start(&self.rc_in_flight, channel_id) else {
            return;
        };
        let recently = self
            .rc_read_at
            .lock()
            .ok()
            .and_then(|read| read.get(channel_id).map(Instant::elapsed))
            .is_some_and(|ago| ago < min_age);
        if recently {
            return;
        }
        // The attempt counts, not only a success: a channel whose list always fails is not asked
        // again at every sync, and a second read does not start while this one is on its way.
        if let Ok(mut read) = self.rc_read_at.lock() {
            read.insert(channel_id.to_owned(), Instant::now());
        }
        let since = self.store.thread_state_since(channel_id).unwrap_or(0);
        let list = match self.remote.rc_list(channel_id, since).await {
            Ok(list) => list,
            Err(error) => {
                log::debug!("thread states of a channel not read: {error}");
                return;
            }
        };
        let states: Vec<ThreadStateRecord> = list
            .threads
            .iter()
            .map(|thread| ThreadStateRecord {
                root_id: thread.root_id.clone(),
                follow: match thread.follow {
                    FeedFollow::Unknown => None,
                    FeedFollow::Cleared => Some(0),
                    FeedFollow::State(state) => Some(state.code()),
                },
                seen_reply_id: thread.seen_reply_id,
                unread_after: thread.unread_after,
            })
            .collect();
        let changed = match self.store.upsert_thread_states(channel_id, &states) {
            Ok(changed) => changed,
            Err(error) => {
                log::warn!("thread states of a channel not stored: {error}");
                return;
            }
        };
        match (list.has_more, list.max_lu) {
            (false, Some(newest)) => {
                if let Err(error) = self.store.set_thread_state_since(channel_id, newest) {
                    log::warn!("thread state cursor not stored: {error}");
                    return;
                }
            }
            // A channel with more entries than one page: the newest page is stored, the cursor
            // stays, and every later read asks for the same page again. The older part is not
            // fetched: whether the list pages further back is not known.
            (true, _) => log::debug!("more thread states than one page: the cursor stays"),
            (false, None) => {}
        }
        if changed {
            self.announce(channel_id, true);
        }
    }
}
