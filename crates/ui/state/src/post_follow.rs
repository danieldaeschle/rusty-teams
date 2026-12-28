use std::collections::{HashMap, HashSet};

use gpui_kit::*;
use teams_core::PostFollowState;

use crate::app_state::AppState;
use crate::runtime;

pub fn turn_off_notifications() -> String {
    app_base::ui_locale::tr("state.notifications.turn_off")
}

type PostKey = (String, String);

#[derive(Default)]
pub struct PostFollows {
    states: HashMap<PostKey, PostFollowState>,
    requested: HashSet<PostKey>,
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

/// A change made here or an answer of `getrcmetadata` first, then what the channel feed gave.
fn resolve_follow(
    known: Option<PostFollowState>,
    stored: Option<&store::ThreadStateRecord>,
) -> Option<PostFollowState> {
    known.or_else(|| stored.and_then(stored_follow))
}

/// Whether the channel feed already said something about following this thread (also that Teams
/// has none), so `getrcmetadata` has nothing to add.
fn feed_knows_follow(record: Option<&store::ThreadStateRecord>) -> bool {
    record.is_some_and(|record| record.follow.is_some())
}

/// Whether a thread has replies the feed marked unread: its newest reply is above the bookmark
/// Teams writes when a reply is marked unread (the bookmark is gone once the thread is read).
pub fn thread_has_unread(record: &store::ThreadStateRecord, newest_reply_id: i64) -> bool {
    record
        .unread_after
        .is_some_and(|bookmark| newest_reply_id > bookmark)
}

impl AppState {
    /// A change made here or an answer of `getrcmetadata` first, then what the channel feed gave.
    pub fn post_follow_state(&self, channel_id: &str, root_id: &str) -> Option<PostFollowState> {
        let known = self
            .post_follows
            .states
            .get(&post_key(channel_id, root_id))
            .copied();
        if known.is_some() {
            return known;
        }
        let stored = self.store.thread_state(channel_id, root_id).ok()?;
        resolve_follow(None, stored.as_ref())
    }

    /// The roots of the threads of a channel that Teams said are followed when the channel feed was
    /// last read for them. A cache: a thread that has since left the newest page of the feed keeps
    /// the state it had, so it may be listed although it was unfollowed on another device.
    pub fn followed_thread_roots(&self, channel_id: &str) -> Vec<String> {
        self.store
            .thread_states(channel_id)
            .unwrap_or_default()
            .into_iter()
            .filter(|record| {
                let known = self
                    .post_follows
                    .states
                    .get(&post_key(channel_id, &record.root_id))
                    .copied();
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

    pub fn request_post_follow_state(
        &mut self,
        channel_id: &str,
        root_id: &str,
        cx: &mut Context<Self>,
    ) {
        let key = post_key(channel_id, root_id);
        let stored = self.store.thread_state(channel_id, root_id).ok().flatten();
        if feed_knows_follow(stored.as_ref()) || !self.post_follows.requested.insert(key) {
            return;
        }
        let Some(engine) = self.engine.clone() else {
            return;
        };
        let (channel, root) = (channel_id.to_owned(), root_id.to_owned());
        let requested = vec![root.clone()];
        let requested_channel = channel.clone();
        let receiver = runtime::spawn(async move {
            engine
                .post_follow_states(&requested_channel, &requested)
                .await
        });
        cx.spawn(async move |this, cx| {
            let outcome = receiver.await;
            this.update(cx, |state, cx| match outcome {
                Ok(Ok(states)) => {
                    if let Some(follow_state) = states.get(&root) {
                        state
                            .post_follows
                            .states
                            .insert(post_key(&channel, &root), *follow_state);
                        cx.emit(crate::app_state::AppEvent::Directory);
                        cx.notify();
                    }
                }
                _ => {
                    state
                        .post_follows
                        .requested
                        .remove(&post_key(&channel, &root));
                }
            })
            .ok();
        })
        .detach();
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
        let previous = self.post_follows.states.get(&key).copied();
        let next = if followed {
            PostFollowState::ExplicitFollow
        } else {
            PostFollowState::ExplicitUnfollow
        };
        self.post_follows.states.insert(key.clone(), next);
        cx.emit(crate::app_state::AppEvent::Directory);
        cx.notify();
        let Some(engine) = engine_or_demo else {
            self.raise_notice(follow_notice(followed), None, cx);
            return;
        };
        let (channel, root) = (channel_id.to_owned(), root_id.to_owned());
        self.run_channel_action(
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
                match previous {
                    Some(previous) => state.post_follows.states.insert(key, previous),
                    None => state.post_follows.states.remove(&key),
                };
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
        feed_knows_follow, follow_failure, follow_label, follow_notice, post_followed,
        resolve_follow, stored_follow, thread_has_unread,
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

    #[test]
    fn a_thread_the_feed_said_something_about_needs_no_metadata_request() {
        assert!(feed_knows_follow(Some(&record(Some(2), None))));
        assert!(
            feed_knows_follow(Some(&record(Some(0), None))),
            "Teams has none: also known"
        );
        assert!(
            !feed_knows_follow(Some(&record(None, Some(40)))),
            "markers only"
        );
        assert!(!feed_knows_follow(None));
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
