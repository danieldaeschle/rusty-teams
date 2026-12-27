use crate::engine::{Delta, SyncEngine};
use crate::remote::Remote;

impl<R: Remote> SyncEngine<R> {
    /// Graph does not tell which replies of a Threads channel were also sent to the channel; the
    /// feed of the web client does. Looked at when a sync brought replies. A failed read keeps
    /// what is known: the flags are only ever added.
    pub(crate) async fn mark_shared_replies(&self, team_id: &str, channel_id: &str, delta: &Delta) {
        let has_replies = delta
            .added
            .iter()
            .chain(&delta.updated)
            .any(|record| record.reply_to_id.is_some());
        if !has_replies || !self.store.channel_threaded(channel_id).unwrap_or(false) {
            return;
        }
        let Ok(Some(team_thread_id)) = self.store.team_thread_id(team_id) else {
            return;
        };
        let found = match self
            .remote
            .shared_reply_ids(&team_thread_id, channel_id)
            .await
        {
            Ok(found) => found,
            Err(error) => {
                log::debug!("replies shared to {channel_id} not read: {error}");
                return;
            }
        };
        let Ok(known) = self.store.shared_reply_ids(channel_id) else {
            return;
        };
        // Only to tell whether anything changed: marking a known id again would change nothing, but
        // it would still make the view build its rows again.
        let new: Vec<String> = found.into_iter().filter(|id| !known.contains(id)).collect();
        if new.is_empty() || self.store.mark_shared_replies(channel_id, &new).is_err() {
            return;
        }
        self.announce(channel_id, true);
    }
}
