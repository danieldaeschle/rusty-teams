//! Unread mail count for the Mail button of the app bar, polled from the Outlook inbox.

use std::time::Duration;

use chrono::Utc;
use gpui_kit::Context;
use graph::InboxMail;
use store::Store;

use crate::app_state::{AppEvent, AppState};
use crate::runtime;

/// Outlook on the web; the Mail button opens it embedded where the platform can, else in the browser.
pub const OUTLOOK_MAIL_URL: &str = "https://outlook.office.com/mail/";
const POLL_INTERVAL: Duration = Duration::from_secs(60);
const META_MAIL_IN_RAIL: &str = "rail.mail";
const META_MAIL_OPEN_IN_APP: &str = "rail.mail.open_in_app";
const META_MAIL_NATIVE_VIEW: &str = "rail.mail.native_view";
const DEMO_UNREAD: u32 = 4;

/// The rail, the mail list and the Mail pane redraw on `AppEvent::Mail`, not on every
/// state change.
pub(crate) fn mail_changed(cx: &mut Context<AppState>) {
    cx.emit(AppEvent::Mail);
    cx.notify();
}

/// Shown unless the user turned it off; a local setting, Teams knows no such button.
pub fn stored_mail_in_rail(store: &Store) -> bool {
    store.meta(META_MAIL_IN_RAIL).ok().flatten().as_deref() != Some("false")
}

/// Where the platform can embed Outlook, the button opens it in the app unless the user
/// chose the browser; the page is then never loaded.
pub fn stored_mail_open_in_app(store: &Store) -> bool {
    store.meta(META_MAIL_OPEN_IN_APP).ok().flatten().as_deref() != Some("false")
}

/// The native inbox list and preview are a debug view (Settings > Help), off by default:
/// the Mail button opens Outlook on the web instead.
pub fn stored_mail_native_view(store: &Store) -> bool {
    store.meta(META_MAIL_NATIVE_VIEW).ok().flatten().as_deref() == Some("true")
}

pub fn initial_mail_unread(demo: bool) -> Option<u32> {
    demo.then_some(DEMO_UNREAD)
}

pub fn initial_mail_messages(demo: bool) -> Vec<InboxMail> {
    if !demo {
        return Vec::new();
    }
    let now = Utc::now();
    [
        ("Mara Lindqvist", "Release notes for Friday", "Hi all, the notes are ready for review. Please add your team's items by Thursday noon.", 12, false),
        ("Jonas Ortega", "Re: Staging access", "Thanks, it works now. I also opened the firewall rule for the test runners.", 95, false),
        ("Lea Schneider", "Lunch on Thursday?", "The new place near the station has a table for six at 12:15.", 180, true),
        ("Contoso IT", "Planned maintenance on Saturday", "Mail and Teams may be unavailable between 22:00 and 23:30.", 300, false),
        ("HR Team", "Your expense report was approved", "Your report from last week was approved.", 900, true),
        ("Priya Raman", "Budget 2027 draft", "Attached is the first draft. The cloud line grew, see tab 3.", 1600, false),
    ]
    .into_iter()
    .enumerate()
    .map(|(index, (from, subject, preview, minutes_ago, is_read))| InboxMail {
        id: format!("demo-mail-{index}"),
        subject: subject.to_owned(),
        from_name: from.to_owned(),
        from_address: String::new(),
        received: Some(now - chrono::Duration::minutes(minutes_ago)),
        preview: preview.to_owned(),
        is_read,
        web_link: OUTLOOK_MAIL_URL.to_owned(),
    })
    .collect()
}

impl AppState {
    pub fn set_mail_in_rail(&mut self, enabled: bool, cx: &mut Context<Self>) {
        self.mail_in_rail = enabled;
        let _ = self
            .store
            .set_meta(META_MAIL_IN_RAIL, if enabled { "true" } else { "false" });
        if enabled {
            self.refresh_mail_unread(cx);
        } else {
            self.mail_outlook = None;
        }
        mail_changed(cx);
    }

    pub fn set_mail_open_in_app(&mut self, enabled: bool, cx: &mut Context<Self>) {
        self.mail_open_in_app = enabled;
        let _ = self.store.set_meta(
            META_MAIL_OPEN_IN_APP,
            if enabled { "true" } else { "false" },
        );
        if !enabled {
            self.mail_outlook = None;
        }
        mail_changed(cx);
    }

    /// Turns the native inbox list and preview of the Mail tab on or off.
    pub fn set_mail_native_view(&mut self, enabled: bool, cx: &mut Context<Self>) {
        self.mail_native_view = enabled;
        let _ = self.store.set_meta(
            META_MAIL_NATIVE_VIEW,
            if enabled { "true" } else { "false" },
        );
        if enabled {
            if self.mail_list_open && self.mail_outlook.is_none() {
                self.refresh_mail_messages(cx);
            }
        } else {
            self.mail_preview = None;
        }
        mail_changed(cx);
    }

    /// The Mail tab is open: with the native view, load the list now and keep it fresh
    /// with the poll.
    pub fn set_mail_list_open(&mut self, open: bool, cx: &mut Context<Self>) {
        self.mail_list_open = open;
        if open {
            self.refresh_mail_messages(cx);
        }
    }

    /// Full Outlook showing `link`; `None` goes back to the native list and drops the web view.
    pub fn open_outlook(&mut self, link: Option<String>, cx: &mut Context<Self>) {
        if self.mail_outlook != link {
            self.mail_outlook = link;
            mail_changed(cx);
        }
        if self.mail_outlook.is_none() {
            self.refresh_mail_messages(cx);
        }
    }

    pub fn refresh_mail_messages(&mut self, cx: &mut Context<Self>) {
        if self.mode.demo || !self.mail_in_rail || !self.mail_native_view {
            return;
        }
        let Some(engine) = self.engine.clone() else {
            return;
        };
        self.mail_list_generation += 1;
        let generation = self.mail_list_generation;
        let receiver = runtime::spawn(async move { engine.remote().inbox_messages().await });
        cx.spawn(async move |this, cx| {
            let Ok(result) = receiver.await else {
                return;
            };
            this.update(cx, |state, cx| {
                if state.mail_list_generation != generation {
                    return;
                }
                state.mail_messages_loaded = true;
                match result {
                    Ok(messages) => {
                        state.mail_messages_failed = false;
                        state.mail_messages = messages;
                    }
                    Err(error) => {
                        if !std::mem::replace(&mut state.mail_messages_failed, true) {
                            crate::diagnostics::record(format!(
                                "mail: inbox list not read: {error}"
                            ));
                        }
                    }
                }
                mail_changed(cx);
            })
            .ok();
        })
        .detach();
    }

    /// Starts the poll once; each round skips the request while the button is hidden.
    pub(crate) fn start_mail_poll(&mut self, cx: &mut Context<Self>) {
        let work =
            self.mode.capabilities().context == app_base::account_context::TeamsContext::Work;
        if self.mode.demo || self.mail_polling || !work {
            return;
        }
        self.mail_polling = true;
        self.poll_mail(cx);
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(POLL_INTERVAL).await;
                if this.update(cx, |state, cx| state.poll_mail(cx)).is_err() {
                    break;
                }
            }
        })
        .detach();
    }

    /// The count always; the list only while it is on screen (not under full Outlook).
    fn poll_mail(&mut self, cx: &mut Context<Self>) {
        self.refresh_mail_unread(cx);
        if self.mail_list_open && self.mail_outlook.is_none() {
            self.refresh_mail_messages(cx);
        }
    }

    pub fn refresh_mail_unread(&mut self, cx: &mut Context<Self>) {
        if self.mode.demo || !self.mail_in_rail {
            return;
        }
        let Some(engine) = self.engine.clone() else {
            return;
        };
        self.mail_count_generation += 1;
        let generation = self.mail_count_generation;
        let receiver = runtime::spawn(async move { engine.remote().inbox_unread_count().await });
        cx.spawn(async move |this, cx| {
            let Ok(result) = receiver.await else {
                return;
            };
            this.update(cx, |state, cx| match result {
                _ if state.mail_count_generation != generation => {}
                Ok(count) => {
                    state.mail_unread_failed = false;
                    if state.mail_unread != Some(count) {
                        state.mail_unread = Some(count);
                        mail_changed(cx);
                    }
                }
                Err(error) => {
                    if !std::mem::replace(&mut state.mail_unread_failed, true) {
                        crate::diagnostics::record(format!(
                            "mail: inbox unread count not read: {error}"
                        ));
                    }
                }
            })
            .ok();
        })
        .detach();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_mail_button_is_on_until_turned_off() {
        let store = Store::open_in_memory().unwrap();
        assert!(stored_mail_in_rail(&store));
        store.set_meta(META_MAIL_IN_RAIL, "false").unwrap();
        assert!(!stored_mail_in_rail(&store));
        store.set_meta(META_MAIL_IN_RAIL, "true").unwrap();
        assert!(stored_mail_in_rail(&store));
    }

    #[test]
    fn mail_opens_in_the_app_until_the_browser_is_chosen() {
        let store = Store::open_in_memory().unwrap();
        assert!(stored_mail_open_in_app(&store));
        store.set_meta(META_MAIL_OPEN_IN_APP, "false").unwrap();
        assert!(!stored_mail_open_in_app(&store));
        assert!(stored_mail_in_rail(&store));
    }

    #[test]
    fn the_native_mail_view_is_off_until_turned_on() {
        let store = Store::open_in_memory().unwrap();
        assert!(!stored_mail_native_view(&store));
        store.set_meta(META_MAIL_NATIVE_VIEW, "true").unwrap();
        assert!(stored_mail_native_view(&store));
        store.set_meta(META_MAIL_NATIVE_VIEW, "false").unwrap();
        assert!(!stored_mail_native_view(&store));
    }

    #[test]
    fn demo_shows_a_count_and_a_real_account_waits_for_the_inbox() {
        assert_eq!(initial_mail_unread(true), Some(DEMO_UNREAD));
        assert_eq!(initial_mail_unread(false), None);
    }

    #[test]
    fn the_demo_list_matches_the_demo_count_newest_first() {
        let messages = initial_mail_messages(true);
        let unread = messages.iter().filter(|mail| !mail.is_read).count();
        assert_eq!(unread, DEMO_UNREAD as usize);
        assert!(messages.iter().any(|mail| mail.is_read));
        assert!(
            messages
                .windows(2)
                .all(|pair| pair[0].received > pair[1].received)
        );
        assert!(initial_mail_messages(false).is_empty());
    }
}
