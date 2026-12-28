use std::collections::HashMap;

use gpui_kit::*;
use teams_core::PostFollowState;

use crate::app_state::AppState;

pub fn turn_off_notifications() -> String {
    app_base::ui_locale::tr("state.notifications.turn_off")
}

type PostKey = (String, String);

/// A follow or unfollow made here, from the moment it is sent until Teams answered. The label
/// shows it at once; afterwards the store has it, and the store is what the label reads.
#[derive(Default)]
pub struct PostFollows {
    pending: HashMap<PostKey, (PostFollowState, u64)>,
    changes: u64,
}

impl PostFollows {
    fn get(&self, key: &PostKey) -> Option<PostFollowState> {
        self.pending.get(key).map(|(state, _)| *state)
    }

    /// Shows `state` until `settle` is called with the returned number. Gives back what was
    /// pending before, for a change that fails.
    fn begin(
        &mut self,
        key: PostKey,
        state: PostFollowState,
    ) -> (u64, Option<(PostFollowState, u64)>) {
        self.changes += 1;
        let previous = self.pending.insert(key, (state, self.changes));
        (self.changes, previous)
    }

    /// Takes the change `number` back, unless a later change of the same post is pending.
    fn settle(&mut self, key: &PostKey, number: u64) {
        if self
            .pending
            .get(key)
            .is_some_and(|(_, latest)| *latest == number)
        {
            self.pending.remove(key);
        }
    }

    fn restore(&mut self, key: PostKey, previous: Option<(PostFollowState, u64)>) {
        match previous {
            Some(previous) => self.pending.insert(key, previous),
            None => self.pending.remove(&key),
        };
    }
}

fn post_key(channel_id: &str, root_id: &str) -> PostKey {
    (channel_id.to_owned(), root_id.to_owned())
}

/// Teams reads the explicit reply chain state first, then implicit participation.
pub fn post_followed(state: Option<PostFollowState>, participated: bool) -> bool {
    match state {
        Some(state) => state.followed(),
        None => participated,
    }
}

pub fn follow_label(followed: bool) -> String {
    if followed {
        app_base::ui_locale::tr("state.notifications.turn_off")
    } else {
        app_base::ui_locale::tr("state.notifications.turn_on")
    }
}

pub fn follow_notice(followed: bool) -> String {
    if followed {
        app_base::ui_locale::tr("state.post_follow.turned_on")
    } else {
        app_base::ui_locale::tr("state.post_follow.turned_off")
    }
}

pub fn follow_failure(followed: bool) -> String {
    if followed {
        app_base::ui_locale::tr("state.post_follow.turn_on_failed")
    } else {
        app_base::ui_locale::tr("state.post_follow.turn_off_failed")
    }
}

/// The state the store keeps from the channel feed, as a follow state.
fn stored_follow(record: &store::ThreadStateRecord) -> Option<PostFollowState> {
    PostFollowState::from_code(u64::try_from(record.follow?).ok()?)
}

/// A change in flight first, then what the lists and feeds of Teams gave.
fn resolve_follow(
    known: Option<PostFollowState>,
    stored: Option<&store::ThreadStateRecord>,
) -> Option<PostFollowState> {
    known.or_else(|| stored.and_then(stored_follow))
}

/// Whether a thread has replies the feed marked unread: its newest reply is above the bookmark
/// Teams writes when a reply is marked unread (the bookmark is gone once the thread is read).
pub fn thread_has_unread(record: &store::ThreadStateRecord, newest_reply_id: i64) -> bool {
    record
        .unread_after
        .is_some_and(|bookmark| newest_reply_id > bookmark)
}

impl AppState {
    /// A change in flight first, then what the lists and feeds of Teams gave. `None` for a thread
    /// Teams says nothing about.
    pub fn post_follow_state(&self, channel_id: &str, root_id: &str) -> Option<PostFollowState> {
        let known = self.post_follows.get(&post_key(channel_id, root_id));
        if known.is_some() {
            return known;
        }
        let stored = self.store.thread_state(channel_id, root_id).ok()?;
        resolve_follow(None, stored.as_ref())
    }

    /// The roots of the threads of a channel that Teams said are followed when the channel's list
    /// was last read (at start, when the channel syncs). A cache that the next read of the channel
    /// brings up to date, also for a change made on another device.
    pub fn followed_thread_roots(&self, channel_id: &str) -> Vec<String> {
        self.store
            .thread_states(channel_id)
            .unwrap_or_default()
            .into_iter()
            .filter(|record| {
                let known = self
                    .post_follows
                    .get(&post_key(channel_id, &record.root_id));
                resolve_follow(known, Some(record)).is_some_and(PostFollowState::followed)
            })
            .map(|record| record.root_id)
            .collect()
    }

    /// The stored state of a thread, for `thread_has_unread` with the newest reply id it has.
    pub fn thread_state(
        &self,
        channel_id: &str,
        root_id: &str,
    ) -> Option<store::ThreadStateRecord> {
        self.store.thread_state(channel_id, root_id).ok()?
    }

    pub fn set_post_followed(
        &mut self,
        channel_id: &str,
        root_id: &str,
        followed: bool,
        cx: &mut Context<Self>,
    ) {
        let Some(engine_or_demo) = self.chat_action_engine(cx) else {
            return;
        };
        let key = post_key(channel_id, root_id);
        let next = if followed {
            PostFollowState::ExplicitFollow
        } else {
            PostFollowState::ExplicitUnfollow
        };
        let (number, previous) = self.post_follows.begin(key.clone(), next);
        cx.emit(crate::app_state::AppEvent::Directory);
        cx.notify();
        let Some(engine) = engine_or_demo else {
            // The demo has no store row to take over: the change stays shown.
            self.raise_notice(follow_notice(followed), None, cx);
            return;
        };
        let (channel, root) = (channel_id.to_owned(), root_id.to_owned());
        let settled_key = key.clone();
        self.run_channel_action_settled(
            follow_failure(followed),
            async move {
                let annotation_failure =
                    engine.set_post_followed(&channel, &root, followed).await?;
                if let Some(error) = annotation_failure {
                    log::warn!("post follow annotation not written: {error}");
                }
                Ok(())
            },
            move |state, cx| {
                state.post_follows.restore(key, previous);
                cx.emit(crate::app_state::AppEvent::Directory);
                cx.notify();
            },
            // The engine stored the change before it answered: the store has it from here on.
            move |state, cx| {
                state.post_follows.settle(&settled_key, number);
                cx.emit(crate::app_state::AppEvent::Directory);
                cx.notify();
            },
            Some(follow_notice(followed)),
            cx,
        );
    }
}

#[cfg(test)]
mod tests {
    use teams_core::PostFollowState;

    use super::{
        follow_failure, follow_label, follow_notice, post_followed, resolve_follow, stored_follow,
        thread_has_unread,
    };

    fn record(follow: Option<i64>, unread_after: Option<i64>) -> store::ThreadStateRecord {
        store::ThreadStateRecord {
            root_id: "1".to_owned(),
            follow,
            seen_reply_id: Some(90),
            unread_after,
        }
    }

    #[test]
    fn a_stored_follow_code_is_read_back_as_the_state_teams_gave() {
        assert_eq!(
            stored_follow(&record(Some(3), None)),
            Some(PostFollowState::ExplicitUnfollow)
        );
        assert_eq!(
            stored_follow(&record(Some(2), None)),
            Some(PostFollowState::ImplicitFollow)
        );
        assert_eq!(stored_follow(&record(None, None)), None);
        assert_eq!(stored_follow(&record(Some(99), None)), None);
    }

    fn key() -> super::PostKey {
        ("19:c".to_owned(), "1".to_owned())
    }

    #[test]
    fn a_change_in_flight_is_shown_until_it_settles_and_a_later_change_outlives_an_earlier_one() {
        let mut follows = super::PostFollows::default();
        let (first, previous) = follows.begin(key(), PostFollowState::ExplicitFollow);
        assert_eq!(previous, None);
        assert_eq!(follows.get(&key()), Some(PostFollowState::ExplicitFollow));
        let (second, previous) = follows.begin(key(), PostFollowState::ExplicitUnfollow);
        assert_eq!(previous, Some((PostFollowState::ExplicitFollow, first)));
        // The first answer arrives: the second change is still pending and stays.
        follows.settle(&key(), first);
        assert_eq!(follows.get(&key()), Some(PostFollowState::ExplicitUnfollow));
        follows.settle(&key(), second);
        assert_eq!(follows.get(&key()), None, "the store has it now");
    }

    #[test]
    fn a_failed_change_restores_what_was_pending_before() {
        let mut follows = super::PostFollows::default();
        let (first, _) = follows.begin(key(), PostFollowState::ExplicitFollow);
        let (_, previous) = follows.begin(key(), PostFollowState::ExplicitUnfollow);
        follows.restore(key(), previous);
        assert_eq!(follows.get(&key()), Some(PostFollowState::ExplicitFollow));
        follows.settle(&key(), first);
        assert_eq!(follows.get(&key()), None);
        let (_, previous) = follows.begin(key(), PostFollowState::ExplicitFollow);
        follows.restore(key(), previous);
        assert_eq!(follows.get(&key()), None, "nothing was pending before");
    }

    #[test]
    fn what_was_done_here_wins_over_what_the_feed_stored() {
        let stored = record(Some(3), None);
        assert_eq!(
            resolve_follow(Some(PostFollowState::ExplicitFollow), Some(&stored)),
            Some(PostFollowState::ExplicitFollow)
        );
        assert_eq!(
            resolve_follow(None, Some(&stored)),
            Some(PostFollowState::ExplicitUnfollow)
        );
        assert_eq!(resolve_follow(None, Some(&record(Some(0), None))), None);
        assert_eq!(resolve_follow(None, None), None);
    }

    #[test]
    fn a_thread_is_unread_only_when_a_reply_is_above_the_bookmark() {
        assert!(thread_has_unread(&record(None, Some(60)), 90));
        assert!(!thread_has_unread(&record(None, Some(90)), 90));
        assert!(
            !thread_has_unread(&record(None, None), 90),
            "bookmark gone: read"
        );
    }

    #[test]
    fn explicit_state_wins_over_participation() {
        assert!(!post_followed(
            Some(PostFollowState::ExplicitUnfollow),
            true
        ));
        assert!(post_followed(Some(PostFollowState::ExplicitFollow), false));
        assert!(post_followed(Some(PostFollowState::ImplicitFollow), false));
        assert!(post_followed(None, true));
        assert!(!post_followed(None, false));
    }

    #[test]
    fn labels_and_notices_use_teams_strings() {
        assert_eq!(follow_label(true), "Turn off notifications");
        assert_eq!(follow_label(false), "Turn on notifications");
        assert_eq!(follow_notice(false), "Notifications turned off");
        assert_eq!(follow_notice(true), "Notifications turned on");
        assert_eq!(follow_failure(false), "Couldn't turn off notifications");
        assert_eq!(follow_failure(true), "Couldn't turn on notifications");
    }
}
