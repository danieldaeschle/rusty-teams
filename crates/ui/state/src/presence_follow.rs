use gpui_kit::*;
use serde::{Deserialize, Serialize};
use store::Store;

use crate::app_state::{AppEvent, AppState};
use crate::data::{Presence, PresenceKind};
use crate::runtime;

const FOLLOWED_META_KEY: &str = "presence.followed";
pub fn notify_when_available() -> String {
    app_base::ui_locale::tr("state.presence.notify_when_available")
}
pub fn turn_off_notifications() -> String {
    app_base::ui_locale::tr("state.notifications.turn_off")
}
pub fn manage_status_notifications() -> String {
    app_base::ui_locale::tr("state.presence.manage_notifications")
}
pub fn status_notifications_description() -> String {
    app_base::ui_locale::tr("state.presence.notifications_description")
}
pub fn turn_off() -> String {
    app_base::ui_locale::tr("state.presence.turn_off")
}
pub fn now_available() -> String {
    app_base::ui_locale::tr("state.presence.now_available")
}
pub fn now_offline() -> String {
    app_base::ui_locale::tr("state.presence.now_offline")
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FollowedPerson {
    pub user_id: String,
    pub name: String,
    /// In the address book of the account, as Teams keeps it. What is not there yet is sent at the
    /// next start; somebody the account cannot take stays on this computer.
    #[serde(default)]
    pub on_account: bool,
}

/// Teams follows no more people than this.
const MOST_FOLLOWED: usize = 15;

/// The list after a read of the account: people followed or dropped in Teams, plus those the
/// account does not have yet.
fn merged(local: &[FollowedPerson], account: Vec<(String, String)>) -> Vec<FollowedPerson> {
    let waiting = local
        .iter()
        .filter(|person| !person.on_account)
        .filter(|person| {
            !account
                .iter()
                .any(|(user_id, _)| *user_id == person.user_id)
        })
        .cloned()
        .collect::<Vec<_>>();
    account
        .into_iter()
        .map(|(user_id, name)| FollowedPerson {
            user_id,
            name,
            on_account: true,
        })
        .chain(waiting)
        .collect()
}

pub fn load_followed(store: &Store) -> Vec<FollowedPerson> {
    store
        .meta(FOLLOWED_META_KEY)
        .ok()
        .flatten()
        .and_then(|json| serde_json::from_str(&json).ok())
        .unwrap_or_default()
}

fn save_followed(store: &Store, followed: &[FollowedPerson]) {
    if let Ok(json) = serde_json::to_string(followed) {
        let _ = store.set_meta(FOLLOWED_META_KEY, &json);
    }
}

/// Teams only tells about a change to available or offline from another known status.
pub fn status_change_text(previous: Presence, next: PresenceKind) -> Option<String> {
    let Presence::Live(previous) = previous else {
        return None;
    };
    if previous == next || previous == PresenceKind::Unknown {
        return None;
    }
    match next {
        PresenceKind::Available | PresenceKind::AvailableOutOfOffice
            if !previous.is_available() =>
        {
            Some(now_available())
        }
        PresenceKind::Offline if previous != PresenceKind::Offline => Some(now_offline()),
        _ => None,
    }
}

pub fn follow_notice(name: &str, follow: bool) -> String {
    if follow {
        app_base::ui_locale::tr_with("state.presence.following", &[("name", name)])
    } else {
        app_base::ui_locale::tr_with("state.presence.unfollowing", &[("name", name)])
    }
}

impl AppState {
    pub fn one_on_one_partner(&self, chat_id: &str) -> Option<FollowedPerson> {
        if teams_core::is_notes_chat(chat_id) {
            return None;
        }
        let chat = self.sidebar.chats.iter().find(|chat| chat.id == chat_id)?;
        if !crate::data::is_one_on_one(chat) {
            return None;
        }
        crate::data::others(chat, self.directory.me.as_ref())
            .into_iter()
            .find_map(|(user_id, name)| {
                let user_id = user_id.filter(|user_id| !store::is_bot_id(user_id))?;
                Some(FollowedPerson {
                    user_id,
                    name,
                    on_account: false,
                })
            })
    }

    pub fn is_presence_followed(&self, user_id: &str) -> bool {
        self.followed_presence
            .iter()
            .any(|person| person.user_id == user_id)
    }

    pub fn set_presence_followed(
        &mut self,
        user_id: &str,
        name: &str,
        follow: bool,
        cx: &mut Context<Self>,
    ) {
        if follow == self.is_presence_followed(user_id) {
            return;
        }
        if follow && self.followed_presence.len() >= MOST_FOLLOWED {
            let text = app_base::ui_locale::tr_with(
                "state.presence.follow_limit",
                &[("count", &MOST_FOLLOWED.to_string())],
            );
            self.raise_notice(text, None, cx);
            return;
        }
        if follow {
            self.followed_presence.push(FollowedPerson {
                user_id: user_id.to_owned(),
                name: name.to_owned(),
                on_account: false,
            });
            self.request_presence(vec![user_id.to_owned()], cx);
        } else {
            self.followed_presence
                .retain(|person| person.user_id != user_id);
        }
        save_followed(&self.store, &self.followed_presence);
        self.raise_notice(follow_notice(name, follow), None, cx);
        self.changed(cx);
        self.send_followed(user_id.to_owned(), name.to_owned(), follow, cx);
    }

    fn send_followed(
        &mut self,
        user_id: String,
        name: String,
        follow: bool,
        cx: &mut Context<Self>,
    ) {
        let Some(engine) = self.engine.clone().filter(|_| !self.mode.read_only) else {
            return;
        };
        let sent_id = user_id.clone();
        let sent = runtime::spawn(async move { engine.set_followed(&sent_id, follow).await });
        cx.spawn(async move |this, cx| {
            let sent = matches!(sent.await, Ok(Ok(())));
            this.update(cx, |state, cx| {
                state.followed_sent(user_id, name, follow, sent, cx)
            })
            .ok();
        })
        .detach();
    }

    fn followed_sent(
        &mut self,
        user_id: String,
        name: String,
        follow: bool,
        sent: bool,
        cx: &mut Context<Self>,
    ) {
        let person = self
            .followed_presence
            .iter_mut()
            .find(|person| person.user_id == user_id);
        match (follow, sent, person) {
            (true, true, Some(person)) => person.on_account = true,
            // Turned off while the request was on its way.
            (true, true, None) => return self.send_followed(user_id, name, false, cx),
            (false, false, None) => {
                self.raise_notice(
                    app_base::ui_locale::tr_with(
                        "state.presence.unfollow_failed",
                        &[("name", &name)],
                    ),
                    None,
                    cx,
                );
                self.followed_presence.push(FollowedPerson {
                    user_id,
                    name,
                    on_account: true,
                });
            }
            _ => return,
        }
        save_followed(&self.store, &self.followed_presence);
        self.changed(cx);
    }

    /// Brings the list of the account here, and people followed before it was read there.
    pub fn sync_followed(&mut self, cx: &mut Context<Self>) {
        let Some(engine) = self.engine.clone().filter(|_| !self.mode.read_only) else {
            return;
        };
        let before = self.followed_presence.clone();
        let read = runtime::spawn(async move { engine.followed_people().await });
        cx.spawn(async move |this, cx| {
            let Ok(Ok(account)) = read.await else {
                return;
            };
            this.update(cx, |state, cx| {
                // A click meanwhile is newer than the answer; the next start reads again.
                if state.followed_presence != before {
                    return;
                }
                let account = account
                    .into_iter()
                    .map(|contact| (contact.user_id, contact.name))
                    .collect();
                state.followed_presence = merged(&before, account);
                save_followed(&state.store, &state.followed_presence);
                let room = MOST_FOLLOWED.saturating_sub(
                    state
                        .followed_presence
                        .iter()
                        .filter(|person| person.on_account)
                        .count(),
                );
                let waiting: Vec<FollowedPerson> = state
                    .followed_presence
                    .iter()
                    .filter(|person| !person.on_account)
                    .take(room)
                    .cloned()
                    .collect();
                for person in waiting {
                    state.send_followed(person.user_id, person.name, true, cx);
                }
                state.watch_followed_presence(cx);
                state.changed(cx);
            })
            .ok();
        })
        .detach();
    }

    pub fn watch_followed_presence(&mut self, cx: &mut Context<Self>) {
        let user_ids: Vec<String> = self
            .followed_presence
            .iter()
            .map(|person| person.user_id.clone())
            .collect();
        if !user_ids.is_empty() {
            self.request_presence(user_ids, cx);
        }
    }

    pub(crate) fn note_followed_change(
        &mut self,
        user_id: &str,
        previous: Presence,
        next: PresenceKind,
    ) {
        if !self.is_presence_followed(user_id) {
            return;
        }
        if let Some(text) = status_change_text(previous, next) {
            self.followed_changes.push((user_id.to_owned(), text));
        }
    }

    pub(crate) fn announce_followed_changes(&mut self, cx: &mut Context<Self>) {
        for (user_id, text) in std::mem::take(&mut self.followed_changes) {
            cx.emit(AppEvent::FollowedStatus { user_id, text });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{
        FollowedPerson, follow_notice, merged, now_available, now_offline, status_change_text,
    };
    use crate::data::{Presence, PresenceKind};

    #[test]
    fn only_a_change_to_available_or_offline_is_announced() {
        let busy = Presence::Live(PresenceKind::Busy);
        assert_eq!(
            status_change_text(busy, PresenceKind::Available),
            Some(now_available())
        );
        assert_eq!(
            status_change_text(busy, PresenceKind::Offline),
            Some(now_offline())
        );
        assert_eq!(status_change_text(busy, PresenceKind::Away), None);
        assert_eq!(status_change_text(busy, PresenceKind::OutOfOffice), None);
        let available = Presence::Live(PresenceKind::Available);
        assert_eq!(status_change_text(available, PresenceKind::Available), None);
        assert_eq!(
            status_change_text(available, PresenceKind::AvailableOutOfOffice),
            None
        );
        assert_eq!(
            status_change_text(busy, PresenceKind::AvailableOutOfOffice),
            Some(now_available())
        );
    }

    #[test]
    fn the_account_decides_and_what_it_does_not_have_yet_stays() {
        let person = |user_id: &str, on_account| FollowedPerson {
            user_id: user_id.into(),
            name: user_id.into(),
            on_account,
        };
        let local = [
            person("new", false),
            person("dropped", true),
            person("ann", false),
        ];
        let account = ["ann", "bob"]
            .map(|id| (id.to_owned(), id.to_owned()))
            .to_vec();
        assert_eq!(
            merged(&local, account),
            [
                person("ann", true),
                person("bob", true),
                person("new", false)
            ]
        );
        let before: FollowedPerson = serde_json::from_str(r#"{"user_id":"a","name":"A"}"#).unwrap();
        assert!(!before.on_account);
    }

    #[test]
    fn the_first_known_status_is_not_announced() {
        assert_eq!(
            status_change_text(Presence::Loading, PresenceKind::Available),
            None
        );
        assert_eq!(
            status_change_text(
                Presence::Cached(PresenceKind::Busy),
                PresenceKind::Available
            ),
            None
        );
        assert_eq!(
            status_change_text(
                Presence::Live(PresenceKind::Unknown),
                PresenceKind::Available
            ),
            None
        );
    }

    #[test]
    fn the_notice_uses_the_teams_text() {
        assert_eq!(
            follow_notice("Anna", true),
            "You are now following the presence of Anna"
        );
        assert_eq!(
            follow_notice("Anna", false),
            "You are no longer following the presence of Anna"
        );
    }
}
