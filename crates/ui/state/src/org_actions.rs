use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

use app_base::orgs::{Org, Orgs};
use gpui_kit::Context;

use crate::app_state::{AppEvent, AppState};

/// A chat or channel the command line opens, at the start or in the running app.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OpenTarget {
    /// The chat at this place by newest message, from 0.
    Chat(usize),
    Channel(usize),
    /// A chat or channel by id; waits until a sync has brought it into the sidebar.
    Conversation(String),
    /// A message of a chat or channel, from a notification. Waits until the org knows the chat.
    Message {
        conversation_id: String,
        message_id: String,
    },
    /// The Activity tab.
    Activity,
}

/// What the window does for an org: show it, or leave it after Microsoft refused its sign-in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OrgRequest {
    /// Show `org`, then open `open` once that org knows it.
    Show { org: Org, open: Option<OpenTarget> },
    /// Open the target in the org that knows it.
    Open(OpenTarget),
    /// Show the account with this name, or the default one.
    Account(Option<String>),
    /// Show this org of its account and open the target there, from another account's window.
    OpenHere(OpenTarget),
    /// Go back to the home org, stop the refused guest org and say so.
    Refused(String),
    /// The guest org removed the account: close it if it is open, and drop it from the list.
    Gone(String),
    /// An org answers a ring: the call another org holds ends first, as an answer ends the
    /// running call within one org.
    HangUpElsewhere,
}

impl AppState {
    pub fn take_org_list(&mut self, mut list: Vec<Org>) -> bool {
        list.retain(|org| !self.gone_orgs.contains(&org.id));
        if self.orgs.list == list {
            return false;
        }
        self.orgs.replace_list(list);
        if self.shown {
            self.save_orgs(&self.orgs);
        }
        true
    }

    /// Drops a guest org that removed the account, now and from every later org list.
    pub fn drop_gone_org(&mut self, org_id: &str, cx: &mut Context<Self>) {
        self.gone_orgs.insert(org_id.to_owned());
        self.org_sign_in.remove(org_id);
        self.org_unread.remove(org_id);
        if self.take_org_list(self.orgs.list.clone()) {
            self.apply_recording_rights();
            cx.emit(AppEvent::Status);
        }
    }

    /// The guest org removed the account. The window closes the org if it is open first, so its
    /// own state never loses its org while it is still shown.
    pub(crate) fn org_gone(&mut self, org_id: &str, cx: &mut Context<Self>) {
        cx.emit(AppEvent::Org(OrgRequest::Gone(org_id.to_owned())));
        if !self.orgs.active_guest().is_some_and(|org| org.id == org_id) {
            self.drop_gone_org(org_id, cx);
        }
    }

    /// The org this state holds: its guest org, else the home org.
    pub fn org(&self) -> Option<&Org> {
        self.orgs.current()
    }

    /// A guest org has no calendar for the account, like in Teams.
    pub fn calendar_available(&self) -> bool {
        self.orgs.active_guest().is_none() && self.mode.capabilities().calendar()
    }

    /// Orgs to offer in the account menu; a single org needs no switcher, like Teams.
    pub fn switchable_orgs(&self) -> Vec<&Org> {
        let on = |org: &&Org| self.orgs.is_on(org);
        let orgs: Vec<&Org> = self.orgs.list.iter().filter(on).collect();
        if orgs.len() > 1 { orgs } else { Vec::new() }
    }

    /// Takes which orgs of the account are switched off. Only the org the account shows saves it.
    pub fn take_orgs_off(&mut self, off: Vec<String>, save: bool, cx: &mut Context<Self>) {
        if self.orgs.off == off {
            return;
        }
        self.orgs.off = off;
        if save {
            self.save_orgs(&self.orgs);
        }
        cx.emit(AppEvent::Status);
        cx.notify();
    }

    /// Chats with new messages in `org`, for the account menu; zero for this state's own org.
    pub fn org_unread_count(&self, org: &Org) -> usize {
        if self.orgs.is_active(org) {
            return 0;
        }
        self.org_unread.get(&org.id).map_or(0, |chats| chats.len())
    }

    /// Teams marks an org that needs the user to sign in again with a warning sign.
    pub fn org_needs_sign_in(&self, org: &Org) -> bool {
        !self.orgs.is_active(org) && self.org_sign_in.contains(&org.id)
    }

    /// No live updates and so no notifications come from `org`: the proxy in front of the browser
    /// blocks them. A sign-in warning says more, so this one only counts without it.
    pub fn org_live_blocked(&self, org: &Org) -> bool {
        !self.orgs.is_active(org)
            && !self.org_needs_sign_in(org)
            && self.org_live_blocked.contains(&org.id)
    }

    /// Whether any org in the switcher needs the user to sign in again.
    pub fn any_org_needs_sign_in(&self) -> bool {
        self.switchable_orgs()
            .into_iter()
            .any(|org| self.org_needs_sign_in(org))
    }

    /// Switches the window to `org` in place.
    pub fn switch_org(&mut self, org: &Org, cx: &mut Context<Self>) {
        if self.orgs.is_active(org) {
            return;
        }
        cx.emit(AppEvent::Org(OrgRequest::Show {
            org: org.clone(),
            open: None,
        }));
    }

    /// Shows `org` of this account, also from another account's window.
    pub fn bring_org(&mut self, org: &Org, cx: &mut Context<Self>) {
        cx.emit(AppEvent::Org(OrgRequest::Show {
            org: org.clone(),
            open: None,
        }));
    }

    /// Brings this org to the window with its Activity tab, also from another account.
    pub fn show_activity_here(&mut self, cx: &mut Context<Self>) {
        cx.emit(AppEvent::Org(OrgRequest::OpenHere(OpenTarget::Activity)));
    }

    /// Brings this org to the window, also from another account, and opens the message.
    pub fn show_message_here(
        &mut self,
        conversation_id: String,
        message_id: String,
        cx: &mut Context<Self>,
    ) {
        let target = OpenTarget::Message {
            conversation_id,
            message_id,
        };
        cx.emit(AppEvent::Org(OrgRequest::OpenHere(target)));
    }

    /// Switches the window to `org` and opens the message a notification stands for once the org
    /// knows its chat.
    pub fn switch_org_to_message(
        &mut self,
        org: &Org,
        conversation_id: String,
        message_id: String,
        cx: &mut Context<Self>,
    ) {
        cx.emit(AppEvent::Org(OrgRequest::Show {
            org: org.clone(),
            open: Some(OpenTarget::Message {
                conversation_id,
                message_id,
            }),
        }));
    }

    /// The banner's way out of a guest org that cannot connect, e.g. a sign-in the user cannot finish.
    pub fn leave_guest_org(&mut self, cx: &mut Context<Self>) {
        if self.orgs.active_guest().is_none() {
            return;
        }
        if let Some(home) = self.orgs.list.iter().find(|org| !org.guest).cloned() {
            self.switch_org(&home, cx);
        }
    }

    /// Microsoft refused the open guest org's tokens (e.g. MFA there) and its sign-in did not bring new ones,
    /// or cannot be shown, so the window goes back to the home org and says so.
    /// A running call is not cut: the backend repeats the event, and the window leaves once the call ended.
    pub(crate) fn leave_refused_guest_org(&mut self, tenant_id: &str, cx: &mut Context<Self>) {
        if self.in_call() {
            return;
        }
        cx.emit(AppEvent::Org(OrgRequest::Refused(tenant_id.to_owned())));
    }

    /// Told by the home org once it shows again after [`AppState::leave_refused_guest_org`]; the
    /// org stays marked until it works again.
    pub fn announce_refused_org(&mut self, tenant_id: &str, cx: &mut Context<Self>) {
        self.org_sign_in.insert(tenant_id.to_owned());
        let Some(org) = self.orgs.list.iter().find(|org| org.id == tenant_id) else {
            return;
        };
        // Linux, macOS, and Windows open the guest org's own sign-in before leaving it.
        let key = if cfg!(any(target_os = "linux", target_os = "macos", windows)) {
            "notice.refused_org"
        } else {
            "notice.refused_org_no_sign_in"
        };
        let text = app_base::ui_locale::tr(key).replace("%{name}", &org.name);
        self.raise_notice(text, None, cx);
        cx.emit(AppEvent::Status);
    }

    /// The window stays where it is, because the org's cache cannot be opened.
    pub fn announce_unopened_org(
        &mut self,
        org: &Org,
        error: &store::Error,
        cx: &mut Context<Self>,
    ) {
        let error = crate::notice::errors::describe_store(error);
        let detail = format!("{}: {error}", org.name);
        let text = app_base::ui_locale::tr_with("notice.generic_detail", &[("detail", &detail)]);
        self.raise_notice(text, None, cx);
    }

    /// The foreground epoch changes each time this organization is left.
    pub fn org_visibility_epoch(&self) -> usize {
        self.times_left
    }

    /// Register a cooperative foreground operation only for its confirmed org epoch.
    /// The state does not retain an operation after its last owner drops it.
    pub fn register_org_leave_cancellation(
        &mut self,
        epoch: usize,
        flag: &Arc<AtomicBool>,
    ) -> bool {
        if !self.shown || self.times_left != epoch {
            flag.store(true, Ordering::Release);
            return false;
        }
        self.org_leave_cancellations
            .retain(|flag| flag.strong_count() != 0);
        self.org_leave_cancellations.push(Arc::downgrade(flag));
        true
    }

    /// Cancel foreground operations before the owning engine or organization
    /// leaves, even when its conversation view will not render again.
    pub(crate) fn cancel_org_foreground_operations(&mut self) {
        for flag in self.org_leave_cancellations.drain(..) {
            if let Some(flag) = flag.upgrade() {
                flag.store(true, Ordering::Release);
            }
        }
    }

    /// Marks this state as the one the window shows, and remembers its org for the next start.
    pub fn set_shown(&mut self, shown: bool, cx: &mut Context<Self>) {
        self.shown = shown;
        if shown {
            // Another org may have changed these shared settings while this one was hidden.
            self.weekly_pause = crate::notify::pause::WeeklyPause::load(&self.store);
            self.notifications_paused_until = crate::notify::pause::load(&self.store);
            self.call_output = crate::call::load_output(&self.store);
            self.second_ringer = crate::call::second_ringer::load_second_ringer(&self.store);
            self.headset_buttons = crate::call::headset_buttons::load_headset_buttons(&self.store);
            self.incoming_noise = crate::call::incoming_noise::load_incoming_noise(&self.store);
            self.reload_chat_settings(cx);
            self.refresh_caption_attribution(cx);
            self.reload_spellcheck_settings(cx);
            self.reload_rail_order(cx);
            self.save_orgs(&self.orgs);
        } else {
            self.times_left += 1;
            // Do this synchronously: the old shell may never render again, and
            // a Graph preflight can finish before another view observes us.
            self.cancel_org_foreground_operations();
        }
        // A header lets go of its call when it is hidden, and follows it again when it shows.
        cx.emit(AppEvent::LiveMeeting);
    }

    fn save_orgs(&self, orgs: &Orgs) -> bool {
        if self.mode.demo {
            return false;
        }
        let saved = Orgs::path(&self.account).map(|path| orgs.save(&path));
        if let Some(Err(error)) = &saved {
            self.diagnostics.record(format!(
                "orgs: {} not saved: {error}",
                app_base::orgs::ORGS_FILE
            ));
        }
        matches!(saved, Some(Ok(())))
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use gpui_kit::{AppContext as _, TestAppContext};
    use store::Store;

    use crate::app_state::{AppState, Mode};
    use crate::backend::BackendEvent;

    const GUEST: &str = "11111111-2222-3333-4444-555555555555";

    #[gpui_kit::test]
    fn a_guest_org_that_removed_the_account_leaves_the_list_for_good(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let store = Arc::new(Store::open_in_memory().unwrap());
        // Demo mode: the state must not save the org list over the developer's own.
        let mode = Mode {
            demo: true,
            ..Mode::default()
        };
        let app = cx.update(|cx| cx.new(|_| AppState::new(store, mode)));
        cx.update(|cx| {
            app.update(cx, |state, cx| {
                let org = |id: &str, guest| app_base::orgs::Org {
                    id: id.into(),
                    name: id.into(),
                    guest,
                    member: false,
                };
                let list = vec![org("home", false), org(GUEST, true)];
                state.orgs.list = list.clone();
                state.org_sign_in.insert(GUEST.into());
                state
                    .org_unread
                    .entry(GUEST.into())
                    .or_default()
                    .insert("chat".into());
                state.apply(BackendEvent::OrgGone(GUEST.into()), cx);
                assert_eq!(state.orgs.list, [org("home", false)]);
                assert!(state.org_sign_in.is_empty());
                assert!(state.org_unread.is_empty());
                // The next org list of a start still names it, as Teams does.
                assert!(!state.take_org_list(list.clone()));
                assert_eq!(state.orgs.list, [org("home", false)]);
                // The open guest org keeps its own org until the window has closed it.
                state.gone_orgs.clear();
                state.take_org_list(list.clone());
                state.orgs.activate(&list[1]);
                state.apply(BackendEvent::OrgGone(GUEST.into()), cx);
                assert_eq!(state.orgs.list, list);
                assert_eq!(state.org().map(|org| org.id.as_str()), Some(GUEST));
            })
        });
    }

    #[gpui_kit::test]
    fn an_org_that_refuses_its_session_is_marked_until_it_works_again(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let store = Arc::new(Store::open_in_memory().unwrap());
        let app = cx.update(|cx| cx.new(|_| AppState::new(store, Mode::default())));
        cx.update(|cx| {
            app.update(cx, |state, cx| {
                let org = |id: &str, guest| app_base::orgs::Org {
                    id: id.into(),
                    name: id.into(),
                    guest,
                    member: false,
                };
                state.orgs.list = vec![org("home", false), org(GUEST, true)];
                let guest = state.orgs.list[1].clone();
                assert!(!state.any_org_needs_sign_in());
                state.apply(
                    BackendEvent::OrgSignIn {
                        org_id: GUEST.into(),
                        needed: true,
                    },
                    cx,
                );
                assert!(state.org_needs_sign_in(&guest));
                assert!(state.any_org_needs_sign_in());
                state.apply(
                    BackendEvent::OrgSignIn {
                        org_id: GUEST.into(),
                        needed: false,
                    },
                    cx,
                );
                assert!(!state.any_org_needs_sign_in());
                // A guest org left because its sign-in was refused counts too.
                state.announce_refused_org(GUEST, cx);
                assert!(state.org_needs_sign_in(&guest));
                // The open org is never marked.
                state.orgs.active = Some(GUEST.into());
                assert!(!state.org_needs_sign_in(&guest));
            })
        });
    }

    #[gpui_kit::test]
    fn an_org_the_proxy_blocks_is_marked_until_it_works_again(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let store = Arc::new(Store::open_in_memory().unwrap());
        let app = cx.update(|cx| cx.new(|_| AppState::new(store, Mode::default())));
        cx.update(|cx| {
            app.update(cx, |state, cx| {
                let org = |id: &str, guest| app_base::orgs::Org {
                    id: id.into(),
                    name: id.into(),
                    guest,
                    member: false,
                };
                state.orgs.list = vec![org("home", false), org(GUEST, true)];
                let guest = state.orgs.list[1].clone();
                let blocked = |blocked| BackendEvent::OrgLiveBlocked {
                    org_id: GUEST.into(),
                    blocked,
                };
                state.apply(blocked(true), cx);
                assert!(state.org_live_blocked(&guest));
                // a sign-in warning wins, two signs on one org says nothing more
                state.announce_refused_org(GUEST, cx);
                assert!(!state.org_live_blocked(&guest));
                state.org_sign_in.clear();
                assert!(state.org_live_blocked(&guest));
                state.orgs.active = Some(GUEST.into());
                assert!(!state.org_live_blocked(&guest));
                state.orgs.active = None;
                state.apply(blocked(false), cx);
                assert!(!state.org_live_blocked(&guest));
            })
        });
    }
}
