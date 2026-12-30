//! What a drop of the live connection means for the agents: they hear of it, and the messages
//! written meanwhile are read once the connection is back. The app itself reads only the chat list.

use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;

use chrono::{DateTime, TimeDelta, Utc};
use mcp::{AgentHub, AgentPolicy, ConversationKind, LiveConnection};
use store::Store;

use crate::backend::LiveState;

/// The clocks here and at Teams differ, and a push can be lost shortly before the drop.
const MARGIN: TimeDelta = TimeDelta::minutes(5);
/// The network often fails right after it came back.
pub const RETRIES: [Duration; 2] = [Duration::from_secs(5), Duration::from_secs(30)];

#[derive(Default)]
pub struct ConnectionWatch {
    /// The agents were told that it is lost, and not yet that it is back.
    lost: bool,
    /// Updates were lost and the agents did not hear of it yet.
    untold: bool,
    /// The connection works, whether or not the missed messages were read.
    up: bool,
    /// Counts the reads of missed messages. A new read or a drop makes the ones before it outdated.
    read: u64,
    /// Since when messages are missing that no read got yet.
    since: Option<DateTime<Utc>>,
    /// The conversations whose messages the last read did not get. The next one tries them again.
    failed: HashSet<String>,
}

impl ConnectionWatch {
    /// Whether the agents have to hear that the connection is lost.
    pub fn live_changed(&mut self, live: LiveState) -> bool {
        match live {
            LiveState::Live | LiveState::MessageLoss => {
                // A read that began while it was down does not show all that was missed.
                if !std::mem::replace(&mut self.up, true) {
                    self.read += 1;
                }
                false
            }
            LiveState::Reconnecting | LiveState::Failed => {
                self.up = false;
                self.read += 1;
                !std::mem::replace(&mut self.lost, true)
            }
            LiveState::Off | LiveState::Connecting => false,
        }
    }

    /// Returns the number of this read and since when it has to look: also for what a read before
    /// it did not get. `quiet`: no new loss is known, so its end is no event by itself.
    pub fn read_started(&mut self, since: DateTime<Utc>, quiet: bool) -> (u64, DateTime<Utc>) {
        self.read += 1;
        self.untold |= !quiet;
        let since = self.since.map_or(since, |known| known.min(since));
        self.since = Some(since);
        (self.read, since)
    }

    /// What the last read did not get.
    pub fn failed(&self) -> HashSet<String> {
        self.failed.clone()
    }

    /// What the agents have to hear once this read is over. Nothing while the connection is down:
    /// the next connect asks for another read. `failed`: the conversations it did not get, or None when
    /// it could not look at all.
    pub fn read_ended(
        &mut self,
        read: u64,
        failed: Option<HashSet<String>>,
    ) -> Option<LiveConnection> {
        if read != self.read || !self.up {
            return None;
        }
        if let Some(failed) = failed {
            self.since = None;
            // One more try each: a chat that Teams refuses for good must not hold up every read.
            let tried = std::mem::take(&mut self.failed);
            self.failed = failed.difference(&tried).cloned().collect();
        }
        let untold = std::mem::take(&mut self.untold);
        if std::mem::take(&mut self.lost) {
            Some(LiveConnection::Restored)
        } else {
            untold.then_some(LiveConnection::MessagesMissed)
        }
    }
}

/// `changed` names the chats with a change after a time, also by an edit or a deletion. `read` loads
/// the newest messages of these conversations and returns those that failed. One that still fails
/// after the retries does not hold back the others or the event. Returns those, or
/// None when the store could not be read.
pub async fn read_missed<R: Future<Output = Vec<String>>>(
    hub: Arc<AgentHub>,
    store: Arc<Store>,
    since: DateTime<Utc>,
    retries: &[Duration],
    changed: impl Fn(DateTime<Utc>) -> HashSet<String>,
    read: impl Fn(Vec<String>) -> R,
) -> Option<HashSet<String>> {
    let mut retries = retries.iter();
    let mut failed: Option<HashSet<String>> = None;
    loop {
        // Again on a retry: the user can have changed the access.
        let (hub, store) = (hub.clone(), store.clone());
        let changed = changed(since - MARGIN);
        let wanted = tokio::task::spawn_blocking(move || {
            conversations_to_read(&store, &hub.policy(), since, &changed)
        });
        if let Ok(Ok(mut wanted)) = wanted.await {
            if let Some(failed) = &failed {
                wanted.retain(|id| failed.contains(id));
            }
            let left = match wanted.is_empty() {
                true => Vec::new(),
                false => read(wanted).await,
            };
            if left.is_empty() {
                return Some(HashSet::new());
            }
            failed = Some(left.into_iter().collect());
        }
        let Some(wait) = retries.next() else {
            return failed;
        };
        tokio::time::sleep(*wait).await;
    }
}

/// The allowed conversations with a newer message than their last sync got, by the list just read,
/// and those of `changed`.
/// The newest stored message does not count: a sent one is stored without those before it.
fn conversations_to_read(
    store: &Store,
    policy: &AgentPolicy,
    since: DateTime<Utc>,
    changed: &HashSet<String>,
) -> store::Result<Vec<String>> {
    let since = since - MARGIN;
    let chats = store.recent_chats(usize::MAX >> 1)?;
    let chats = chats.into_iter().map(|chat| {
        let kind = if chat.kind.eq_ignore_ascii_case("meeting") {
            ConversationKind::Meeting
        } else {
            ConversationKind::Chat
        };
        (kind, chat.id, chat.last_message_at)
    });
    let sidebar = store.sidebar()?;
    let channels = sidebar.channels_once().map(|(_, channel)| {
        let id = channel.id.clone();
        (ConversationKind::Channel, id, channel.last_message_at)
    });
    let wanted = chats
        .chain(channels)
        .filter(|(kind, id, _)| policy.can_read(*kind, id))
        .filter(|(_, id, last)| {
            if changed.contains(id) {
                return true;
            }
            let synced = || store.sync_state(id).ok().flatten();
            last.is_some_and(|last| last > since)
                && *last > synced().and_then(|state| state.newest_seen)
        })
        .map(|(_, id, _)| id)
        .collect();
    Ok(wanted)
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    use mcp::Access;
    use store::{ChannelRecord, ChatRecord, MessageRecord, SyncState, TeamRecord};

    use super::*;

    fn got_all() -> Option<HashSet<String>> {
        Some(HashSet::new())
    }

    fn at(minute: i64) -> DateTime<Utc> {
        DateTime::from_timestamp(1_800_000_000 + minute * 60, 0).unwrap()
    }

    #[test]
    fn a_drop_is_told_once_and_ends_after_the_messages_were_read() {
        let mut watch = ConnectionWatch::default();
        assert!(!watch.live_changed(LiveState::Connecting));
        assert!(!watch.live_changed(LiveState::Live));
        assert!(watch.live_changed(LiveState::Reconnecting));
        assert!(!watch.live_changed(LiveState::Connecting));
        assert!(!watch.live_changed(LiveState::Failed));
        assert!(!watch.live_changed(LiveState::Live));
        let (read, _) = watch.read_started(at(1), false);
        assert_eq!(
            watch.read_ended(read, got_all()),
            Some(LiveConnection::Restored)
        );
        assert!(watch.live_changed(LiveState::Reconnecting), "a new drop");
    }

    #[test]
    fn only_the_read_after_the_last_drop_ends_it() {
        let mut watch = ConnectionWatch::default();
        watch.live_changed(LiveState::Failed);
        watch.live_changed(LiveState::Live);
        let (first, _) = watch.read_started(at(1), false);
        assert!(!watch.live_changed(LiveState::Reconnecting));
        // The chat list read of the first connect can end after the second drop.
        let (while_down, _) = watch.read_started(at(2), false);
        assert_eq!(watch.read_ended(while_down, got_all()), None);
        watch.live_changed(LiveState::Live);
        assert_eq!(
            watch.read_ended(while_down, got_all()),
            None,
            "it began too early"
        );
        let (second, since) = watch.read_started(at(3), false);
        assert_eq!(since, at(1), "what the first drop missed is still open");
        assert_eq!(watch.read_ended(first, got_all()), None);
        assert_eq!(
            watch.read_ended(second, got_all()),
            Some(LiveConnection::Restored)
        );
        let (third, since) = watch.read_started(at(9), false);
        assert_eq!(since, at(9));
        watch.read_ended(third, None);
        let (fourth, since) = watch.read_started(at(12), false);
        assert_eq!(since, at(9), "the store could not be read");
        let one: HashSet<String> = ["one".to_owned()].into();
        watch.read_ended(fourth, Some(one.clone()));
        let (fifth, since) = watch.read_started(at(15), false);
        assert_eq!((since, watch.failed()), (at(15), one.clone()));
        watch.read_ended(fifth, Some(one));
        assert!(watch.failed().is_empty(), "it is tried again only once");
    }

    #[test]
    fn every_loss_on_a_working_connection_is_told() {
        let mut watch = ConnectionWatch::default();
        for _ in 0..2 {
            assert!(!watch.live_changed(LiveState::MessageLoss));
            let (read, _) = watch.read_started(at(1), false);
            assert_eq!(
                watch.read_ended(read, got_all()),
                Some(LiveConnection::MessagesMissed)
            );
        }
    }

    #[test]
    fn a_second_look_is_told_only_when_the_first_did_not_end() {
        let mut watch = ConnectionWatch::default();
        watch.live_changed(LiveState::MessageLoss);
        let (first, _) = watch.read_started(at(1), false);
        assert_eq!(
            watch.read_ended(first, got_all()),
            Some(LiveConnection::MessagesMissed)
        );
        let (again, _) = watch.read_started(at(1), true);
        assert_eq!(watch.read_ended(again, got_all()), None);

        watch.read_started(at(2), false);
        let (again, _) = watch.read_started(at(2), true);
        assert_eq!(
            watch.read_ended(again, got_all()),
            Some(LiveConnection::MessagesMissed)
        );
    }

    #[test]
    fn a_failed_read_is_tried_again() {
        let store = Arc::new(Store::open_in_memory().unwrap());
        store
            .upsert_chats(
                &[("missed", 1), ("edited", -99)].map(|(id, minute)| ChatRecord {
                    id: id.to_owned(),
                    last_message_at: Some(at(minute)),
                    ..ChatRecord::default()
                }),
            )
            .unwrap();
        let policy = AgentPolicy {
            enabled: true,
            chats: Access::All,
            ..AgentPolicy::default()
        };
        let (ui, _receiver) = tokio::sync::mpsc::unbounded_channel();
        let hub = AgentHub::new(store.clone(), policy, ui);
        let reads = |failures: usize| {
            let count = Cell::new(0);
            crate::runtime::handle().block_on(read_missed(
                hub.clone(),
                store.clone(),
                at(0),
                &[Duration::ZERO; 2],
                |since| {
                    assert_eq!(since, at(0) - MARGIN);
                    ["edited".to_owned()].into()
                },
                |mut ids| {
                    ids.sort();
                    match count.get() {
                        0 => assert_eq!(ids, ["edited", "missed"]),
                        _ => assert_eq!(ids, ["edited"], "only what failed"),
                    }
                    count.set(count.get() + 1);
                    let failed = (count.get() <= failures).then(|| "edited".to_owned());
                    std::future::ready(failed.into_iter().collect())
                },
            ));
            count.get()
        };
        assert_eq!(reads(0), 1);
        assert_eq!(reads(1), 2);
        assert_eq!(reads(9), 3);
    }

    #[test]
    fn only_allowed_chats_with_unread_messages_since_the_drop_are_read() {
        let store = Store::open_in_memory().unwrap();
        let chat = |id: &str, minute: i64| ChatRecord {
            id: id.to_owned(),
            kind: "group".to_owned(),
            last_message_at: Some(at(minute)),
            ..ChatRecord::default()
        };
        store
            .upsert_chats(&[
                chat("missed", 61),
                chat("stored", 61),
                chat("quiet", 10),
                chat("secret", 61),
            ])
            .unwrap();
        let stored = |id: &str, minute: i64| MessageRecord {
            conversation_id: id.to_owned(),
            message_id: format!("{id}-{minute}"),
            created_at: at(minute),
            attachments_json: "[]".to_owned(),
            reactions_json: "[]".to_owned(),
            mentions_json: "[]".to_owned(),
            links_json: "[]".to_owned(),
            ..MessageRecord::default()
        };
        store
            // The user sent the last one, and the sync did not get what came before it.
            .upsert_messages(&[stored("missed", 61), stored("stored", 61)])
            .unwrap();
        for (id, minute) in [("missed", 50), ("stored", 61)] {
            let state = SyncState {
                newest_seen: Some(at(minute)),
                ..SyncState::default()
            };
            store.set_sync_state(id, &state).unwrap();
        }
        let allowed = ["missed", "stored", "quiet"].map(str::to_owned);
        let policy = AgentPolicy {
            enabled: true,
            chats: Access::Selected(allowed.into()),
            ..AgentPolicy::default()
        };
        let none = HashSet::new();
        let wanted = conversations_to_read(&store, &policy, at(60), &none).unwrap();
        assert_eq!(wanted, ["missed"]);
        // An edit or a deletion moves no last message.
        let changed = ["quiet", "secret"].map(str::to_owned).into();
        let mut wanted = conversations_to_read(&store, &policy, at(60), &changed).unwrap();
        wanted.sort();
        assert_eq!(wanted, ["missed", "quiet"]);

        let team = TeamRecord {
            id: "team".to_owned(),
            name: "Team".to_owned(),
        };
        let channel = |id: &str| ChannelRecord {
            id: id.to_owned(),
            team_id: "team".to_owned(),
            name: id.to_owned(),
            membership_type: None,
            last_message_at: Some(at(61)),
            unread: false,
        };
        store.upsert_teams(&[team]).unwrap();
        store
            .upsert_channels(&[channel("posts"), channel("other")])
            .unwrap();
        let policy = AgentPolicy {
            channels: Access::Selected(["posts".to_owned()].into()),
            ..policy
        };
        let wanted = conversations_to_read(&store, &policy, at(60), &none).unwrap();
        assert_eq!(wanted, ["missed", "posts"]);
    }
}
