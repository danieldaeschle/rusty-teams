use std::collections::HashMap;
use std::sync::Arc;
use std::time::Instant;

use gpui_kit::*;
use teams_core::PersonProfile;

use crate::app_state::{AppEvent, AppState, Selection};
use crate::data::existing_one_on_one;
use crate::demo_profiles;
use crate::notice::short_error;
use crate::profile_model::is_stale;

#[derive(Default)]
pub struct ProfileEntry {
    pub profile: Option<Arc<PersonProfile>>,
    pub fetching: bool,
    pub failed: bool,
    fetched_at: Option<Instant>,
}

impl ProfileEntry {
    fn is_fresh(&self, now: Instant) -> bool {
        self.profile.is_some() && self.fetched_at.is_some_and(|at| !is_stale(at, now))
    }
}

pub struct ProfileRequest {
    pub user_id: String,
    pub anchor: Point<Pixels>,
}

/// Profile cards hold decoded profile data. Bound the per-session cache just like avatars.
const PROFILE_CACHE_CAP: usize = 256;

pub type ProfileCache = HashMap<String, ProfileEntry>;

/// Drops the least recently fetched profiles once the cache grows past its cap.
/// In-flight lookups and the profile card currently on screen are kept.
pub fn prune_profiles(cache: &mut ProfileCache, protected: &[&str]) {
    if cache.len() <= PROFILE_CACHE_CAP {
        return;
    }
    let mut stale = cache
        .iter()
        .filter(|(id, entry)| !entry.fetching && !protected.contains(&id.as_str()))
        .map(|(id, entry)| (entry.fetched_at, id.clone()))
        .collect::<Vec<_>>();
    stale.sort_by_key(|(at, _)| *at);
    for (_, id) in stale.into_iter().take(cache.len() - PROFILE_CACHE_CAP) {
        cache.remove(&id);
    }
}

impl AppState {
    pub fn open_profile_card(
        &mut self,
        user_id: &str,
        anchor: Point<Pixels>,
        cx: &mut Context<Self>,
    ) {
        self.profile_request = Some(ProfileRequest {
            user_id: user_id.to_owned(),
            anchor,
        });
        self.request_profile(user_id, false, cx);
        self.request_avatars(vec![user_id.to_owned()], cx);
        cx.emit(AppEvent::Profile);
        cx.notify();
    }

    pub fn take_profile_request(&mut self) -> Option<ProfileRequest> {
        self.profile_request.take()
    }

    pub fn request_profile(&mut self, user_id: &str, force: bool, cx: &mut Context<Self>) {
        let mut protected = Vec::new();
        if let Some(request) = &self.profile_request {
            protected.push(request.user_id.as_str());
        }
        // The 1:1 partner's out-of-office notice reads this cache on every render.
        if let (Some(crate::app_state::Selection::Chat(chat_id)), Some(me)) =
            (&self.selection, self.directory.me.as_ref())
        {
            if let Some(chat) = self.sidebar.chats.iter().find(|chat| &chat.id == chat_id) {
                if crate::data::is_one_on_one(chat) {
                    for member in &chat.members {
                        if member.user_id.as_deref().is_some_and(|id| id != me.user_id) {
                            if let Some(user_id) = &member.user_id {
                                protected.push(user_id.as_str());
                            }
                        }
                    }
                }
            }
        }
        prune_profiles(&mut self.profiles, &protected);
        let now = Instant::now();
        let entry = self.profiles.entry(user_id.to_owned()).or_default();
        if entry.fetching || (!force && entry.is_fresh(now)) {
            return;
        }
        let owned_id = user_id.to_owned();
        let receiver = if self.mode.demo {
            crate::runtime::spawn(demo_profiles::load(owned_id.clone()))
        } else if let Some(engine) = self.engine.clone() {
            let id = owned_id.clone();
            crate::runtime::spawn(async move {
                engine
                    .person_profile(&id)
                    .await
                    .map_err(|error| short_error(&error))
            })
        } else {
            entry.failed = true;
            self.changed(cx);
            return;
        };
        entry.fetching = true;
        entry.failed = false;
        self.changed(cx);
        cx.spawn(async move |this, cx| {
            let result = receiver
                .await
                .unwrap_or_else(|_| Err("cancelled".to_owned()));
            this.update(cx, |state, cx| state.finish_profile(&owned_id, result, cx))
                .ok();
        })
        .detach();
    }

    fn finish_profile(
        &mut self,
        user_id: &str,
        result: Result<PersonProfile, String>,
        cx: &mut Context<Self>,
    ) {
        let entry = self.profiles.entry(user_id.to_owned()).or_default();
        entry.fetching = false;
        match result {
            Ok(profile) => {
                let related: Vec<String> = profile
                    .manager
                    .iter()
                    .chain(&profile.direct_reports)
                    .map(|person| person.id.clone())
                    .collect();
                entry.profile = Some(Arc::new(profile));
                entry.failed = false;
                entry.fetched_at = Some(Instant::now());
                self.request_avatars(related, cx);
            }
            Err(_) => entry.failed = true,
        }
        self.changed(cx);
    }

    pub fn copy_profile_email(&mut self, email: &str, cx: &mut Context<Self>) {
        cx.write_to_clipboard(ClipboardItem::new_string(email.to_owned()));
        self.raise_notice("Email copied".to_owned(), None, cx);
    }

    pub fn open_chat_with(&mut self, user_id: &str, cx: &mut Context<Self>) {
        self.with_one_on_one(user_id, cx, |state, chat_id, cx| {
            state.select(Selection::Chat(chat_id.to_owned()), cx)
        });
    }

    /// Teams starts a 1:1 call from the profile card; the 1:1 chat is the call thread.
    pub fn call_person(&mut self, user_id: &str, with_video: bool, cx: &mut Context<Self>) {
        self.with_one_on_one(user_id, cx, move |state, chat_id, cx| {
            if with_video {
                state.start_chat_video_call(chat_id, cx);
            } else {
                state.start_chat_call(chat_id, cx);
            }
        });
    }

    fn with_one_on_one(
        &mut self,
        user_id: &str,
        cx: &mut Context<Self>,
        then: impl FnOnce(&mut Self, &str, &mut Context<Self>) + 'static,
    ) {
        let existing =
            existing_one_on_one(&self.sidebar.chats, self.directory.me.as_ref(), user_id)
                .map(|chat| chat.id.clone());
        if let Some(chat_id) = existing {
            then(self, &chat_id, cx);
            return;
        }
        if self.mode.read_only {
            self.raise_notice("Read-only mode: chat not created".to_owned(), None, cx);
            return;
        }
        let Some(engine) = self.engine.clone() else {
            self.raise_notice("No chat with this person yet".to_owned(), None, cx);
            return;
        };
        let user_id = user_id.to_owned();
        let receiver = crate::runtime::spawn(async move {
            engine
                .create_one_on_one(&user_id)
                .await
                .map_err(|error| short_error(&error))
        });
        cx.spawn(async move |this, cx| {
            let outcome = receiver
                .await
                .unwrap_or_else(|_| Err("cancelled".to_owned()));
            this.update(cx, |state, cx| match outcome {
                Ok(chat_id) => {
                    state.reload_sidebar(cx);
                    then(state, &chat_id, cx);
                }
                Err(reason) => {
                    state.raise_notice(format!("Chat could not be opened: {reason}"), None, cx)
                }
            })
            .ok();
        })
        .detach();
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use crate::profile_state::{PROFILE_CACHE_CAP, ProfileCache, ProfileEntry, prune_profiles};

    #[test]
    fn profile_cache_is_bounded_and_keeps_in_flight_entries() {
        let mut cache = ProfileCache::new();
        for index in 0..(PROFILE_CACHE_CAP + 5) {
            cache.insert(
                format!("u{index}"),
                ProfileEntry {
                    fetched_at: Some(Instant::now() - Duration::from_secs(index as u64)),
                    ..ProfileEntry::default()
                },
            );
        }
        let in_flight = format!("u{}", PROFILE_CACHE_CAP);
        cache.get_mut(&in_flight).unwrap().fetching = true;
        prune_profiles(&mut cache, &[]);
        assert_eq!(cache.len(), PROFILE_CACHE_CAP);
        assert!(cache.contains_key(&in_flight));
    }
}
