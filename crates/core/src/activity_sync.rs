use std::collections::HashSet;
use std::sync::Mutex;
use std::time::Duration;

use chatsvc::{ActivitySnapshot, MentionActivity, MentionKind, mentions_of};
use chrono::Utc;
use store::Store;
use tokio::time::Instant;

use crate::engine::SyncEngine;
use crate::error::Result;
use crate::events::CoreEvent;
use crate::remote::Remote;

const META_ACTIVITY_FEED: &str = "activity_feed";
/// Teams adds a tag mention to the feed about two seconds after the message. A push refreshes the
/// stored feed then, so it is looked at every second this many times before the feed is fetched.
const TAG_MENTION_LOOKS: usize = 5;
const TAG_MENTION_LOOK_EVERY: Duration = Duration::from_secs(1);
/// The feed is fetched a second time after this long, for an entry that comes late.
const TAG_MENTION_LAST_FETCH_AFTER: Duration = Duration::from_secs(15);
/// How long a lookup waits for one fetch, with those of other lookups before it.
const TAG_MENTION_FETCH_LIMIT: Duration = Duration::from_secs(10);

pub fn stored_activity_feed(store: &Store) -> Option<ActivitySnapshot> {
    let text = store.meta(META_ACTIVITY_FEED).ok().flatten()?;
    serde_json::from_str(&text).ok()
}

#[derive(Default)]
pub(crate) struct ActivityState {
    refreshing: bool,
    refresh_requested: bool,
    snapshot: Option<ActivitySnapshot>,
    loaded: bool,
    marked_read: HashSet<String>,
    marked_all_read_ms: Option<i64>,
}

impl ActivityState {
    fn begin_refresh(&mut self) -> bool {
        if self.refreshing {
            self.refresh_requested = true;
            return false;
        }
        self.refreshing = true;
        true
    }

    fn refresh_again(&mut self) -> bool {
        if std::mem::take(&mut self.refresh_requested) {
            return true;
        }
        self.refreshing = false;
        false
    }

    /// A fetch can start before a mark-read PUT lands; keep the mark until the server shows it.
    fn apply_local_marks(&mut self, snapshot: &mut ActivitySnapshot) {
        self.marked_read.retain(|message_id| {
            snapshot
                .items
                .iter()
                .any(|item| item.message_id == *message_id && !snapshot.is_read(item))
        });
        for message_id in &self.marked_read {
            snapshot.mark_read(message_id);
        }
        match self.marked_all_read_ms {
            Some(marked_ms) if snapshot.horizons.bookmark_ms >= marked_ms => {
                self.marked_all_read_ms = None;
            }
            Some(marked_ms) => snapshot.mark_all_read(marked_ms),
            None => {}
        }
    }

    fn load(&mut self, store: &Store) {
        if !self.loaded {
            self.snapshot = stored_activity_feed(store);
            self.loaded = true;
        }
    }

    fn current(&mut self, store: &Store) -> Option<ActivitySnapshot> {
        self.load(store);
        self.snapshot.clone()
    }

    fn commit(&mut self, store: &Store, snapshot: ActivitySnapshot) -> Result<bool> {
        self.load(store);
        if self.snapshot.as_ref() == Some(&snapshot) {
            return Ok(false);
        }
        let Ok(text) = serde_json::to_string(&snapshot) else {
            return Ok(false);
        };
        store.set_meta(META_ACTIVITY_FEED, &text)?;
        self.snapshot = Some(snapshot);
        Ok(true)
    }
}

/// Whether the mention of me in this message, by name or through a tag, is unread. `None` when the
/// feed does not list one.
fn unread_mention(
    mentions: &[MentionActivity],
    conversation_id: &str,
    message_id: &str,
) -> Option<bool> {
    mentions
        .iter()
        .find(|mention| {
            mention.kind == MentionKind::Personal
                && mention.source_thread_id == conversation_id
                && mention.source_message_id.as_deref() == Some(message_id)
        })
        .map(|mention| !mention.is_read)
}

impl<R: Remote> SyncEngine<R> {
    /// Whether a tag mentioned in a new channel message has me in it, with the mention unread. The message does not say:
    /// Teams adds the mention to the activity feed of the tag's members only. Waits for that entry,
    /// usually up to 20 seconds and never more than 40. `None` when the last fetch failed: an entry
    /// that came after an earlier one may be missing.
    pub async fn tag_mention_reaches_me(
        &self,
        conversation_id: &str,
        message_id: &str,
    ) -> Option<bool> {
        for _ in 0..TAG_MENTION_LOOKS {
            let stored = self.stored_mentions();
            if let Some(unread) = unread_mention(&stored, conversation_id, message_id) {
                return Some(unread);
            }
            tokio::time::sleep(TAG_MENTION_LOOK_EVERY).await;
        }
        let listed =
            |mentions: Vec<MentionActivity>| unread_mention(&mentions, conversation_id, message_id);
        if let Some(unread) = self.mentions_from_now().await.and_then(listed) {
            return Some(unread);
        }
        tokio::time::sleep(TAG_MENTION_LAST_FETCH_AFTER).await;
        match self.mentions_from_now().await {
            Some(mentions) => Some(listed(mentions).unwrap_or(false)),
            // A push can have stored the entry since.
            None => listed(self.stored_mentions()),
        }
    }

    fn stored_mentions(&self) -> Vec<MentionActivity> {
        let stored = self.activity.lock().unwrap().current(&self.store);
        stored.as_ref().map(mentions_of).unwrap_or_default()
    }

    /// The feed's mentions, fetched no earlier than this call. Several waiting messages, as after a
    /// reconnect, share a fetch.
    async fn mentions_from_now(&self) -> Option<Vec<MentionActivity>> {
        match tokio::time::timeout(TAG_MENTION_FETCH_LIMIT, self.shared_mentions_fetch()).await {
            Ok(Ok(mentions)) => Some(mentions),
            Ok(Err(error)) => {
                self.report(format!("cannot look up a tag mention: {error}"));
                None
            }
            Err(_) => None,
        }
    }

    async fn shared_mentions_fetch(&self) -> Result<Vec<MentionActivity>> {
        let wanted = Instant::now();
        let mut last = self.tag_mention_fetch.lock().await;
        if let Some((started, mentions)) = &*last
            && *started >= wanted
        {
            return Ok(mentions.clone());
        }
        let started = Instant::now();
        let mentions = self.refresh_activity_feed().await?;
        *last = Some((started, mentions.clone()));
        Ok(mentions)
    }

    /// The server feed, stored for the Activity panel; its mentions feed the channel badges.
    pub(crate) async fn refresh_activity_feed(&self) -> Result<Vec<MentionActivity>> {
        let mut snapshot = self.remote.activity_feed().await?;
        let mentions;
        let changed = {
            let mut state = self.activity.lock().unwrap();
            state.apply_local_marks(&mut snapshot);
            mentions = mentions_of(&snapshot);
            state.commit(&self.store, snapshot)?
        };
        if changed {
            let _ = self.events.send(CoreEvent::ActivityChanged);
        }
        Ok(mentions)
    }

    /// A push on the feed conversation: one refresh at a time, a push during it triggers one more.
    pub async fn refresh_activity(&self) {
        let Some(mut guard) = ActivityRefreshGuard::acquire(&self.activity) else {
            return;
        };
        loop {
            if let Err(error) = self.refresh_activity_feed().await {
                self.report(format!("cannot refresh the activity feed: {error}"));
            }
            if !guard.refresh_again() {
                break;
            }
        }
    }

    pub async fn mark_activity_read(&self, message_id: &str) -> Result<()> {
        self.activity
            .lock()
            .unwrap()
            .marked_read
            .insert(message_id.to_owned());
        if let Err(error) = self.remote.mark_activity_read(message_id).await {
            self.activity.lock().unwrap().marked_read.remove(message_id);
            return Err(error);
        }
        self.update_stored_feed(|snapshot| {
            snapshot.mark_read(message_id);
        })
    }

    pub async fn mark_all_activity_read(&self) -> Result<()> {
        let now_ms = Utc::now().timestamp_millis();
        self.activity.lock().unwrap().marked_all_read_ms = Some(now_ms);
        if let Err(error) = self.remote.mark_all_activity_read(now_ms).await {
            self.activity.lock().unwrap().marked_all_read_ms = None;
            return Err(error);
        }
        self.update_stored_feed(|snapshot| snapshot.mark_all_read(now_ms))
    }

    fn update_stored_feed(&self, change: impl FnOnce(&mut ActivitySnapshot)) -> Result<()> {
        let mut state = self.activity.lock().unwrap();
        let Some(mut snapshot) = state.current(&self.store) else {
            return Ok(());
        };
        change(&mut snapshot);
        if state.commit(&self.store, snapshot)? {
            let _ = self.events.send(CoreEvent::ActivityChanged);
        }
        Ok(())
    }
}

struct ActivityRefreshGuard<'a> {
    state: &'a Mutex<ActivityState>,
    active: bool,
}

impl<'a> ActivityRefreshGuard<'a> {
    fn acquire(state: &'a Mutex<ActivityState>) -> Option<Self> {
        let mut guard = state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.begin_refresh().then(|| ActivityRefreshGuard {
            state,
            active: true,
        })
    }

    fn refresh_again(&mut self) -> bool {
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if guard.refresh_again() {
            return true;
        }
        self.active = false;
        false
    }
}

impl Drop for ActivityRefreshGuard<'_> {
    fn drop(&mut self) {
        if self.active {
            let mut guard = self
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            guard.refreshing = false;
            guard.refresh_requested = false;
        }
    }
}

#[cfg(test)]
mod tests {
    use chatsvc::{ActivityHorizons, ActivityItem};

    use super::*;

    fn unread_item(message_id: &str) -> ActivityItem {
        ActivityItem {
            message_id: message_id.to_owned(),
            timestamp_ms: 20,
            version_ms: 20,
            ..ActivityItem::default()
        }
    }

    fn snapshot_of(items: Vec<ActivityItem>, bookmark_ms: i64) -> ActivitySnapshot {
        ActivitySnapshot {
            items,
            horizons: ActivityHorizons {
                seen_ms: 0,
                bookmark_ms,
            },
        }
    }

    #[test]
    fn a_push_during_a_refresh_runs_one_more_refresh() {
        let mut state = ActivityState::default();
        assert!(state.begin_refresh());
        assert!(!state.begin_refresh());
        assert!(!state.begin_refresh());
        assert!(state.refresh_again());
        assert!(!state.refresh_again());
        assert!(state.begin_refresh());
    }

    #[test]
    fn a_local_mark_survives_a_stale_fetch_until_the_server_shows_it() {
        let mut state = ActivityState::default();
        state.marked_read.insert("1".to_owned());
        let mut stale = snapshot_of(vec![unread_item("1"), unread_item("2")], 0);
        state.apply_local_marks(&mut stale);
        assert!(stale.is_read(&stale.items[0]));
        assert!(!stale.is_read(&stale.items[1]));
        assert!(state.marked_read.contains("1"));

        let mut fresh = snapshot_of(vec![unread_item("1")], 0);
        fresh.items[0].read_flag = true;
        state.apply_local_marks(&mut fresh);
        assert!(state.marked_read.is_empty());

        let mut marked_unread_elsewhere = snapshot_of(vec![unread_item("1")], 0);
        state.apply_local_marks(&mut marked_unread_elsewhere);
        assert!(!marked_unread_elsewhere.is_read(&marked_unread_elsewhere.items[0]));
    }

    #[test]
    fn a_pending_mark_all_holds_until_the_bookmark_reaches_it() {
        let mut state = ActivityState {
            marked_all_read_ms: Some(50),
            ..ActivityState::default()
        };
        let mut stale = snapshot_of(vec![unread_item("1")], 0);
        state.apply_local_marks(&mut stale);
        assert!(stale.is_read(&stale.items[0]));
        assert_eq!(state.marked_all_read_ms, Some(50));
        let mut fresh = snapshot_of(vec![unread_item("1")], 50);
        state.apply_local_marks(&mut fresh);
        assert_eq!(state.marked_all_read_ms, None);
    }

    #[test]
    fn writes_start_from_the_snapshot_in_memory() {
        let store = Store::open_in_memory().unwrap();
        let mut state = ActivityState::default();
        assert!(
            state
                .commit(&store, snapshot_of(vec![unread_item("1")], 0))
                .unwrap()
        );
        assert!(
            !state
                .commit(&store, snapshot_of(vec![unread_item("1")], 0))
                .unwrap()
        );
        store.set_meta(META_ACTIVITY_FEED, "not json").unwrap();
        assert_eq!(state.current(&store).unwrap().items.len(), 1);
    }
}
