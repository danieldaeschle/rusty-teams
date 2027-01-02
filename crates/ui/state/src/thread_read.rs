//! A thread of a Threads channel that is read in the pane is read in Teams too.

use gpui_kit::*;

use crate::app_state::{AppEvent, AppState};
use crate::backend::ConnectionState;

/// The id of a message of a channel is its arrival time in milliseconds; a stored id that is not a
/// number (as in a demo) falls back to the time.
pub fn reply_id(record: &store::MessageRecord) -> i64 {
    record
        .message_id
        .parse()
        .unwrap_or_else(|_| record.created_at.timestamp_millis())
}

/// Whether reading the thread changes anything in Teams: it was marked unread, or a reply is newer
/// than the one seen. A thread that the lists never told of counts as not seen yet.
pub fn thread_read_needed(stored: Option<&store::ThreadStateRecord>, newest_reply_id: i64) -> bool {
    stored.is_none_or(|stored| {
        stored.unread_after.is_some()
            || stored
                .seen_reply_id
                .is_none_or(|seen| seen < newest_reply_id)
    })
}

impl AppState {
    /// The id of the newest reply of a thread that the store has, without the root post, a deleted
    /// reply and a call event: the ones the thread shows. `None` for a thread nobody answered.
    pub fn newest_thread_reply_id(&self, channel_id: &str, root_id: &str) -> Option<i64> {
        let messages = self.store.thread_messages(channel_id, root_id).ok()?;
        messages
            .iter()
            .rev()
            .find(|message| {
                message.message_id != root_id
                    && !message.deleted
                    && message.call_event_json.is_none()
            })
            .map(reply_id)
    }

    /// The replies of a thread were seen up to `newest_reply_id`. Teams gets what its own client
    /// writes (the engine decides which writes), and the store keeps the thread as read once Teams
    /// has it. A failure only goes to the diagnostics: the thread stays unread and the next read
    /// of it tries again.
    pub fn mark_thread_read(
        &mut self,
        channel_id: &str,
        root_id: &str,
        newest_reply_id: i64,
        cx: &mut Context<Self>,
    ) {
        if self.mode.read_only {
            return;
        }
        if self.mode.demo {
            if self
                .store
                .set_thread_read(channel_id, root_id, newest_reply_id)
                .is_ok()
            {
                cx.emit(AppEvent::Messages(channel_id.to_owned()));
                cx.notify();
            }
            return;
        }
        let Some(engine) = self.engine.clone() else {
            return;
        };
        if matches!(
            self.connection,
            ConnectionState::Connecting | ConnectionState::NoBrowser
        ) {
            return;
        }
        let (channel, root) = (channel_id.to_owned(), root_id.to_owned());
        let done = crate::runtime::spawn(async move {
            tokio::time::timeout(
                crate::read_receipt::ANSWER_WITHIN,
                engine.mark_thread_read(&channel, &root, newest_reply_id),
            )
            .await
        });
        cx.spawn(async move |this, cx| {
            let result = done.await;
            this.update(cx, |state, _| match result {
                Ok(Ok(Ok(()))) => {}
                Ok(Ok(Err(error))) => state.diagnostics.record_debug(format!(
                    "thread read mark not sent, the thread stays unread: {}",
                    crate::read_receipt::failure_kind(&error)
                )),
                Ok(Err(_)) => state
                    .diagnostics
                    .record_debug("thread read mark not answered, the thread stays unread"),
                Err(_) => state
                    .diagnostics
                    .record_debug("thread read mark not sent, the thread stays unread"),
            })
            .ok();
        })
        .detach();
    }
}

#[cfg(test)]
mod tests {
    use chrono::DateTime;

    use super::{reply_id, thread_read_needed};

    fn stored(seen: Option<i64>, unread_after: Option<i64>) -> store::ThreadStateRecord {
        store::ThreadStateRecord {
            root_id: "1".to_owned(),
            follow: Some(2),
            seen_reply_id: seen,
            unread_after,
        }
    }

    #[test]
    fn a_thread_is_read_when_it_was_marked_unread_or_a_reply_is_newer_than_the_one_seen() {
        assert!(thread_read_needed(Some(&stored(Some(50), Some(40))), 50));
        assert!(thread_read_needed(Some(&stored(Some(50), None)), 60));
        assert!(thread_read_needed(Some(&stored(None, None)), 60));
        // Teams web sends nothing for a thread that is read.
        assert!(!thread_read_needed(Some(&stored(Some(50), None)), 50));
        assert!(!thread_read_needed(Some(&stored(Some(60), None)), 50));
    }

    #[test]
    fn a_thread_the_lists_never_told_of_counts_as_not_seen_yet() {
        assert!(thread_read_needed(None, 50));
    }

    #[test]
    fn a_reply_id_is_the_stored_number_or_else_the_time() {
        let mut record = store::MessageRecord {
            message_id: "1791368005000".to_owned(),
            created_at: DateTime::from_timestamp_millis(1_791_368_009_000).unwrap(),
            ..Default::default()
        };
        assert_eq!(reply_id(&record), 1_791_368_005_000);
        record.message_id = "m0030".to_owned();
        assert_eq!(reply_id(&record), 1_791_368_009_000);
    }
}
