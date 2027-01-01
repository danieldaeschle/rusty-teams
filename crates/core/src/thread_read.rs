//! A thread of a channel that is read here is read in Teams too (`rcmetadata` of its root), and
//! a reply sent from here moves the same markers, as Teams web does.

use chatsvc::{ThreadReadMark, read_horizon};
use chrono::Utc;
use store::MessageRecord;

use crate::engine::SyncEngine;
use crate::error::Result;
use crate::rc_sync::ReadingChannel;
use crate::remote::Remote;

impl<R: Remote> SyncEngine<R> {
    /// The thread is shown and its replies up to `newest_reply_id` were seen. Teams gets what it
    /// gets from its own client: `{chb: 0}` alone when the thread was marked unread, `{ch}` when a
    /// reply is newer than the one seen, nothing when neither. The store follows only after Teams
    /// accepted the writes, so a failed write leaves the thread as it was and the next open tries
    /// again.
    pub async fn mark_thread_read(
        &self,
        channel_id: &str,
        root_id: &str,
        newest_reply_id: i64,
    ) -> Result<()> {
        let key = format!("{channel_id}\n{root_id}");
        let Some(_writing) = ReadingChannel::start(&self.thread_reads_in_flight, &key) else {
            return Ok(());
        };
        let stored = self.store.thread_state(channel_id, root_id)?;
        let unread = stored
            .as_ref()
            .is_some_and(|state| state.unread_after.is_some());
        let behind = stored
            .and_then(|state| state.seen_reply_id)
            .is_none_or(|seen| seen < newest_reply_id);
        if !unread && !behind {
            return Ok(());
        }
        if unread {
            self.remote
                .set_thread_read(channel_id, root_id, ThreadReadMark::ClearUnread)
                .await?;
        }
        if behind {
            self.remote
                .set_thread_read(channel_id, root_id, ThreadReadMark::Newest(newest_reply_id))
                .await?;
        }
        self.store
            .set_thread_read(channel_id, root_id, newest_reply_id)?;
        self.announce(channel_id, true);
        Ok(())
    }

    /// After a reply in a thread of a channel was sent: what Teams web writes next, `{ch}` of the
    /// reply, `rclch` and, for a reply that goes to the channel as well, the channel's
    /// `consumptionhorizon` (without it the channel stays unread on other devices, as the reply is
    /// a post of it). `client_message_id` is the id the reply was sent with; a reply that went
    /// through Graph has none, and `0` stands for it, and it is not in the channel. A failure is
    /// only logged: the reply is sent, and the next open of the thread writes the marker.
    pub(crate) async fn mark_sent_reply_read(
        &self,
        channel_id: &str,
        root_id: &str,
        reply: &MessageRecord,
        client_message_id: Option<&str>,
        to_channel: bool,
    ) {
        let reply_id = reply
            .message_id
            .parse::<i64>()
            .unwrap_or_else(|_| reply.created_at.timestamp_millis());
        let horizon = read_horizon::reply_chain_horizon(
            reply.created_at,
            Utc::now(),
            client_message_id.unwrap_or("0"),
        );
        let channel_horizon = to_channel.then(|| {
            read_horizon::read_after_channel_reply(
                reply.created_at,
                Utc::now(),
                client_message_id.unwrap_or("0"),
            )
        });
        let written = async {
            self.remote
                .set_thread_read(channel_id, root_id, ThreadReadMark::Newest(reply_id))
                .await?;
            self.remote
                .set_reply_chain_horizon(channel_id, &horizon)
                .await?;
            if let Some(channel_horizon) = &channel_horizon {
                self.remote
                    .set_read_horizon(channel_id, channel_horizon)
                    .await?;
            }
            Ok::<(), crate::error::Error>(())
        };
        if let Err(error) = written.await {
            log::warn!("the read marker of a sent reply was not written: {error}");
            return;
        }
        if let Err(error) = self.store.set_thread_read(channel_id, root_id, reply_id) {
            log::warn!("the read marker of a sent reply was not stored: {error}");
            return;
        }
        self.announce(channel_id, true);
    }
}
