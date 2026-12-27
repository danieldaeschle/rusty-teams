use chatsvc::FeedFollow;
use store::ThreadStateRecord;

use crate::engine::{Delta, SyncEngine};
use crate::remote::Remote;

impl<R: Remote> SyncEngine<R> {
    /// Graph does not tell which replies of a Threads channel were also sent to the channel, nor
    /// whether a thread is followed or unread; the feed of the web client does, in one request.
    /// Read when a sync brought replies, on the first sync of the channel since the app started,
    /// and again after a read that failed. A failed read keeps what is known: the shared marks are
    /// only ever added, the thread state is replaced one thread at a time.
    pub(crate) async fn read_channel_feed(&self, team_id: &str, channel_id: &str, delta: &Delta) {
        let has_replies = delta
            .added
            .iter()
            .chain(&delta.updated)
            .any(|record| record.reply_to_id.is_some());
        let first_read = !self
            .feed_read
            .lock()
            .is_ok_and(|read| read.contains(channel_id));
        if !(has_replies || first_read) || !self.store.channel_threaded(channel_id).unwrap_or(false)
        {
            return;
        }
        let Ok(Some(team_thread_id)) = self.store.team_thread_id(team_id) else {
            return;
        };
        let feed = match self.remote.channel_feed(&team_thread_id, channel_id).await {
            Ok(feed) => feed,
            Err(error) => {
                log::debug!("feed of a channel not read: {error}");
                self.forget_feed_read(channel_id);
                return;
            }
        };
        // A failed read of what is stored means everything counts as new: marking again changes
        // nothing, and the thread state does not depend on it.
        let known = self.store.shared_reply_ids(channel_id).unwrap_or_default();
        // Only to tell whether anything changed: marking a known id again would change nothing, but
        // it would still make the view build its rows again.
        let new: Vec<String> = feed
            .shared_reply_ids
            .into_iter()
            .filter(|id| !known.contains(id))
            .collect();
        let marked = if new.is_empty() {
            Ok(false)
        } else {
            self.store
                .mark_shared_replies(channel_id, &new)
                .map(|()| true)
        };
        let states: Vec<ThreadStateRecord> = feed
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
        let stated = self.store.upsert_thread_states(channel_id, &states);
        // Only a read that was stored counts as read. After a failed read or a failed write the
        // channel is read again by the next sync, also one without a reply.
        if marked.is_ok() && stated.is_ok() {
            if let Ok(mut read) = self.feed_read.lock() {
                read.insert(channel_id.to_owned());
            }
        } else {
            self.forget_feed_read(channel_id);
        }
        if marked.unwrap_or(false) || stated.unwrap_or(false) {
            self.announce(channel_id, true);
        }
    }

    fn forget_feed_read(&self, channel_id: &str) {
        if let Ok(mut read) = self.feed_read.lock() {
            read.remove(channel_id);
        }
    }
}
