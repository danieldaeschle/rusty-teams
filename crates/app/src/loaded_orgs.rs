//! The orgs of one loaded account: the home org's state, every guest org opened so far, and the one
//! the account shows. Switching shows another org's views in place; the others keep syncing behind
//! it and stay loaded until the app quits. What spans accounts is in [`crate::loaded_accounts`].

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::Arc;

use app_base::orgs::Org;
use gpui_kit::*;
use store::Store;
use store::account::Account;

use crate::account_session::{self, SessionEvents};
use crate::app_state::{
    AppEvent, AppHandle, AppState, Mode, WebViewProfile, selection_for_or_store,
};
use crate::backend::OpenOrg;
use crate::org_actions::OrgRequest;
use crate::views::shell::OpenTarget;

/// What a guest org's state needs from the session that opened the home org.
pub struct GuestSetup {
    pub account: Account,
    pub mode: Mode,
    /// Guest caches sit beside the home cache the `--database` flag names.
    pub database: Option<PathBuf>,
    pub start_org: Option<Org>,
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    pub browser: Option<crate::linux_browser::BrowserHost>,
    #[cfg(any(windows, target_os = "macos"))]
    pub webview: Option<Arc<webview::WebViewTransport>>,
    pub web_pages: Option<WebViewProfile>,
    pub diagnostics: app_base::diagnostics::SessionDiagnostics,
}

impl GuestSetup {
    /// `restarted`: the app just started, so its previous process may still hold the cache.
    fn open_state(
        &self,
        org: &Org,
        home: &Entity<AppState>,
        restarted: bool,
        cx: &mut App,
    ) -> store::Result<Entity<AppState>> {
        let home = home.read(cx);
        let mut orgs = home.orgs.clone();
        let (org_unread, org_sign_in) = (home.org_unread.clone(), home.org_sign_in.clone());
        let org_live_blocked = home.org_live_blocked.clone();
        let home_store = home.store.clone();
        // One account, one picture folder: the orgs share what an earlier run saved.
        let saved_pictures = home.saved_pictures.clone();
        orgs.activate(org);
        let store = if self.mode.demo {
            let store = Store::open_in_memory().expect("in-memory store");
            crate::demo::seed_guest(&store, org);
            store
        } else {
            let file = orgs.database_file();
            let path = match self.database.as_deref().and_then(std::path::Path::parent) {
                Some(folder) => folder.join(file),
                None => account_session::data_path(&self.account, &file),
            };
            if restarted {
                account_session::open_store_after_restart(&path, &self.account)?
            } else {
                // The window waits for it.
                Store::open_in_account(&path, &self.account)?
            }
        };
        store.take_app_settings_from(home_store);
        Ok(cx.new(|_| {
            let mut state = AppState::new(Arc::new(store), self.mode);
            state.account = self.account.clone();
            state.database = self.database.clone();
            state.saved_pictures = saved_pictures;
            state.orgs = orgs;
            state.org_unread = org_unread;
            state.org_sign_in = org_sign_in;
            state.org_live_blocked = org_live_blocked;
            state.shown = false;
            #[cfg(any(target_os = "linux", target_os = "macos"))]
            {
                state.browser = self.browser.clone().map(|browser| {
                    Arc::new(browser) as Arc<dyn crate::browser_control::BrowserControl>
                });
            }
            #[cfg(any(windows, target_os = "macos"))]
            if let Some(webview) = self.webview.clone() {
                state.browser = Some(crate::webview_sign_in::WebViewSignIn::control(webview));
            }
            #[cfg(windows)]
            {
                state.task_dialog_host = self.webview.clone();
            }
            state.web_pages = self.web_pages.clone();
            state.use_diagnostics(self.diagnostics.clone());
            state
        }))
    }
}

struct Guest {
    org: Org,
    state: Entity<AppState>,
    _subscription: Subscription,
    /// Its sync; empty until the home org signed in, and in the demo.
    open: Option<OpenOrg>,
}

/// How often a guest org that removed the account is checked for the end of its call.
const GONE_POLL: std::time::Duration = std::time::Duration::from_secs(1);

pub struct LoadedOrgs {
    setup: GuestSetup,
    home: Entity<AppState>,
    guests: Vec<Guest>,
    shown: Entity<AppState>,
    /// The window shows this account.
    on_screen: bool,
    /// Guest orgs that removed the account while they held a call: they close when it ends.
    gone_after_call: HashSet<String>,
    /// Guest orgs that ran when they were switched off.
    stopped: HashSet<String>,
    _subscription: Subscription,
}

pub enum LoadedOrgsEvent {
    /// The account shows another org, or should open `open` in the one it shows. `asked`: the
    /// window goes there too when it shows another account.
    Shown {
        open: Option<OpenTarget>,
        asked: bool,
    },
    /// A second process asked for this chat or channel.
    Open(OpenTarget),
    /// Another account was asked for.
    Account(Option<String>),
    /// An org's call started or ended, or an org came or went.
    Call,
    /// This org takes a call: every other one hangs up.
    HangUpElsewhere(Entity<AppState>),
    /// A guest org was stopped; its views go.
    Closed(Entity<AppState>),
}

impl EventEmitter<LoadedOrgsEvent> for LoadedOrgs {}

impl LoadedOrgs {
    pub fn new(
        home: Entity<AppState>,
        setup: GuestSetup,
        on_screen: bool,
        cx: &mut Context<Self>,
    ) -> LoadedOrgs {
        // The mailbox settings it reads also set the date format, so it does not wait for its tab.
        app_calendar_state::calendar(&home, cx);
        crate::agent_api::watch(&home, cx);
        if !on_screen {
            home.update(cx, |state, cx| state.set_shown(false, cx));
        }
        LoadedOrgs {
            setup,
            home: home.clone(),
            guests: Vec::new(),
            shown: home.clone(),
            on_screen,
            gone_after_call: HashSet::new(),
            stopped: HashSet::new(),
            _subscription: cx.subscribe(&home, LoadedOrgs::on_state_event),
        }
    }

    /// Shows the guest org the account showed when the app last ran, if any.
    pub fn show_start_org(&mut self, cx: &mut Context<Self>) {
        if let Some(org) = self.setup.start_org.clone() {
            self.show(&org, None, true, cx);
        }
    }

    pub fn home(&self) -> &Entity<AppState> {
        &self.home
    }

    pub fn shown(&self) -> &Entity<AppState> {
        &self.shown
    }

    /// The home org's state first, then the guest orgs in the order they were opened.
    pub fn states(&self) -> Vec<Entity<AppState>> {
        std::iter::once(self.home.clone())
            .chain(self.guests.iter().map(|guest| guest.state.clone()))
            .collect()
    }

    fn on_state_event(
        &mut self,
        state: Entity<AppState>,
        event: &AppEvent,
        cx: &mut Context<Self>,
    ) {
        match event {
            AppEvent::Org(OrgRequest::Show { org, open }) => {
                self.show(org, open.clone(), false, cx)
            }
            AppEvent::Org(OrgRequest::Open(target)) => {
                cx.emit(LoadedOrgsEvent::Open(target.clone()))
            }
            AppEvent::Org(OrgRequest::OpenHere(target)) => {
                self.show_state(state, Some(target.clone()), true, cx)
            }
            AppEvent::Org(OrgRequest::Account(slot)) => {
                cx.emit(LoadedOrgsEvent::Account(slot.clone()))
            }
            AppEvent::Org(OrgRequest::Refused(tenant_id)) => self.leave_refused(tenant_id, cx),
            AppEvent::Org(OrgRequest::Gone(tenant_id)) => self.leave_gone(tenant_id, cx),
            AppEvent::Org(OrgRequest::HangUpElsewhere) => {
                cx.emit(LoadedOrgsEvent::HangUpElsewhere(state))
            }
            // Asked for in a chat window that stayed open when the user switched orgs or accounts.
            AppEvent::ShowConversation if state != self.shown || !self.on_screen => {
                self.show_state(state, None, true, cx)
            }
            AppEvent::Status | AppEvent::OrgMessage(_) if state == self.home => {
                self.share_account_orgs(cx);
                self.start_waiting(cx);
            }
            // The order is shared, but it is only read with the home account.
            AppEvent::RailOrder if state == self.home && self.shown != self.home => {
                self.shown.update(cx, |_, cx| cx.emit(AppEvent::RailOrder));
            }
            AppEvent::Sidebar => self.share_unread(&state, cx),
            AppEvent::Call => cx.emit(LoadedOrgsEvent::Call),
            _ => {}
        }
    }

    fn show(
        &mut self,
        org: &Org,
        open: Option<OpenTarget>,
        restarted: bool,
        cx: &mut Context<Self>,
    ) {
        // An older notification can still lead to an org that is switched off.
        if !self.home.read(cx).orgs.is_on(org) {
            self.set_org_on(org, true, cx);
        }
        let mut orgs = self.home.read(cx).orgs.clone();
        orgs.activate(org);
        // An org that is not a guest tenant (any more) is the home org: never its cache twice.
        // Nor that of the guest tenant that takes the place of the home org.
        let in_place_of_home = org.guest && self.home.read(cx).orgs.is_active(org);
        let target = if in_place_of_home || orgs.active_guest().is_none() {
            self.home.clone()
        } else if let Some(guest) = self.guests.iter().find(|guest| guest.org.id == org.id) {
            guest.state.clone()
        } else {
            match self.open_guest(org, restarted, cx) {
                Ok(state) => state,
                Err(error) => {
                    self.shown.update(cx, |state, cx| {
                        state.diagnostics.record(format!(
                            "orgs: the cache of a guest org cannot be opened: {}",
                            error.without_path()
                        ));
                        state.announce_unopened_org(org, &error, cx);
                    });
                    return;
                }
            }
        };
        // A chat of a guest org that is no longer listed (a notification from before) is not
        // looked up in the home org.
        let open = open.filter(|_| !org.guest || in_place_of_home || target != self.home);
        self.show_state(target, open, !restarted, cx);
    }

    /// The org whose cache holds the conversation, the shown one first: every org has its own notes
    /// chat under the same id.
    pub fn org_with(&self, target: &OpenTarget, cx: &App) -> Option<Entity<AppState>> {
        let OpenTarget::Conversation(id) = target else {
            return None;
        };
        std::iter::once(self.shown.clone())
            .chain(self.states())
            .find(|org| {
                let state = org.read(cx);
                selection_for_or_store(&state.sidebar, &state.store, id).is_some()
            })
    }

    fn show_state(
        &mut self,
        target: Entity<AppState>,
        open: Option<OpenTarget>,
        asked: bool,
        cx: &mut Context<Self>,
    ) {
        self.switch_to(target, cx);
        cx.emit(LoadedOrgsEvent::Shown { open, asked });
    }

    /// The account shows `target` from now on, without telling the window.
    pub fn switch_to(&mut self, target: Entity<AppState>, cx: &mut Context<Self>) {
        if target != self.shown {
            let previous = std::mem::replace(&mut self.shown, target);
            if self.on_screen {
                leave_screen(&previous, cx);
                take_screen(&self.shown, cx);
            }
        }
        cx.notify();
    }

    /// The window shows this account from now on, or no longer.
    pub fn set_on_screen(&mut self, on_screen: bool, cx: &mut Context<Self>) {
        if self.on_screen == on_screen {
            return;
        }
        self.on_screen = on_screen;
        if on_screen {
            take_screen(&self.shown, cx);
        } else {
            leave_screen(&self.shown, cx);
        }
        cx.notify();
    }

    fn open_guest(
        &mut self,
        org: &Org,
        restarted: bool,
        cx: &mut Context<Self>,
    ) -> store::Result<Entity<AppState>> {
        let state = self.setup.open_state(org, &self.home, restarted, cx)?;
        // Its own sync tells again when it needs a sign-in.
        self.home.update(cx, |state, _| {
            state.org_sign_in.remove(&org.id);
            state.org_live_blocked.remove(&org.id);
        });
        app_calendar_state::calendar(&state, cx);
        crate::agent_api::watch(&state, cx);
        if self.setup.mode.demo {
            crate::demo::start_guest_session(&state, cx);
        }
        if let Some(center) = crate::views::shell::notification_center(cx) {
            center.update(cx, |center, cx| center.watch_org(&state, cx));
        }
        self.guests.push(Guest {
            org: org.clone(),
            state: state.clone(),
            _subscription: cx.subscribe(&state, Self::on_state_event),
            open: None,
        });
        self.share_account_orgs(cx);
        self.start_waiting(cx);
        let home = self.home.clone();
        self.share_unread(&home, cx);
        self.share_unread(&state, cx);
        cx.emit(LoadedOrgsEvent::Call);
        Ok(state)
    }

    /// Starts the sync of every guest org opened before the home org signed in.
    fn start_waiting(&mut self, cx: &mut Context<Self>) {
        if self.setup.mode.demo {
            return;
        }
        let Some(opener) = self.home.read(cx).org_opener.clone() else {
            return;
        };
        for guest in self.guests.iter_mut().filter(|guest| guest.open.is_none()) {
            let store = guest.state.read(cx).store.clone();
            let mut open = opener.open(&guest.org, store);
            if let Some(events) = SessionEvents::new(
                open.events.take(),
                #[cfg(any(target_os = "linux", target_os = "macos"))]
                self.setup.browser.clone(),
                #[cfg(any(windows, target_os = "macos"))]
                self.setup
                    .webview
                    .clone()
                    .map(crate::webview_sign_in::WebViewSignIn::control),
            ) {
                events.forward(guest.state.clone(), cx);
            }
            guest.open = Some(open);
        }
    }

    /// A call, or a call report still waiting for the engine's diagnostics, as on sign-out.
    fn guest_busy(&self, tenant_id: &str, cx: &App) -> bool {
        self.guests.iter().any(|guest| {
            let state = guest.state.read(cx);
            guest.org.id == tenant_id
                && (state.in_call() || state.call_reports_awaiting_diagnostics())
        })
    }

    /// Microsoft refused the guest org's sign-in: back to the home org, and the guest org stops.
    fn leave_refused(&mut self, tenant_id: &str, cx: &mut Context<Self>) {
        // A guest that removed the account closes on its own once its call report is done.
        if self.gone_after_call.contains(tenant_id) || !self.close_guest(tenant_id, cx) {
            return;
        }
        self.home
            .update(cx, |state, cx| state.announce_refused_org(tenant_id, cx));
        self.share_account_orgs(cx);
    }

    /// The guest org removed the account: close it if it is loaded, then drop it everywhere. A
    /// guest in a call stays until the call and its report are done.
    fn leave_gone(&mut self, tenant_id: &str, cx: &mut Context<Self>) {
        if self.guest_busy(tenant_id, cx) {
            if self.gone_after_call.insert(tenant_id.to_owned()) {
                let tenant_id = tenant_id.to_owned();
                cx.spawn(async move |this, cx| {
                    loop {
                        cx.background_executor().timer(GONE_POLL).await;
                        let Ok(busy) = this.update(cx, |orgs, cx| orgs.guest_busy(&tenant_id, cx))
                        else {
                            return;
                        };
                        if !busy {
                            let _ = this.update(cx, |orgs, cx| orgs.leave_gone(&tenant_id, cx));
                            return;
                        }
                    }
                })
                .detach();
            }
            return;
        }
        self.gone_after_call.remove(tenant_id);
        self.close_guest(tenant_id, cx);
        self.home
            .update(cx, |state, cx| state.drop_gone_org(tenant_id, cx));
        self.share_account_orgs(cx);
    }

    /// The switch of a guest org in the settings. Switched off, a loaded org stops; the one in
    /// the window and one in a call stay on.
    pub fn set_org_on(&mut self, org: &Org, on: bool, cx: &mut Context<Self>) {
        let shown =
            self.on_screen && (self.shown.read(cx).org()).is_some_and(|shown| shown.id == org.id);
        let always_runs = !org.guest || self.home.read(cx).orgs.is_active(org);
        if !on && (always_runs || shown || self.guest_busy(&org.id, cx)) {
            return;
        }
        let mut orgs = self.home.read(cx).orgs.clone();
        orgs.set_on(&org.id, on);
        if on {
            // The watch of an org that was opened once does not start again; its sync does.
            if self.stopped.remove(&org.id)
                && let Err(error) = self.open_guest(org, false, cx)
            {
                self.shown.update(cx, |state, cx| {
                    state.announce_unopened_org(org, &error, cx);
                });
            }
        } else if self.close_guest(&org.id, cx) {
            self.stopped.insert(org.id.clone());
        }
        for state in self.states() {
            let save = state == self.shown;
            state.update(cx, |state, cx| {
                if !on {
                    state.org_unread.remove(&org.id);
                }
                state.take_orgs_off(orgs.off.clone(), save, cx);
            });
        }
        cx.notify();
    }

    /// Stops a loaded guest org and shows the home org if it was shown. False when not loaded.
    fn close_guest(&mut self, tenant_id: &str, cx: &mut Context<Self>) -> bool {
        let Some(index) = self
            .guests
            .iter()
            .position(|guest| guest.org.id == tenant_id)
        else {
            return false;
        };
        let guest = self.guests.remove(index);
        guest
            .state
            .update(cx, |state, _| state.clear_call_presence());
        if guest.state == self.shown {
            self.show_state(self.home.clone(), None, false, cx);
        }
        if let Some(center) = crate::views::shell::notification_center(cx) {
            center.update(cx, |center, cx| center.forget_org(&guest.state, cx));
        }
        cx.emit(LoadedOrgsEvent::Closed(guest.state.clone()));
        crate::views::shell::forget_org_parts(&guest.state, cx);
        crate::views::chat_pop_out::close_windows_of(&guest.state, cx);
        for state in self.states() {
            state.update(cx, |state, _| {
                state.org_unread.remove(tenant_id);
            });
        }
        cx.emit(LoadedOrgsEvent::Call);
        true
    }

    /// The saved list of an earlier version does not know which orgs the account is a member of.
    /// A sync started from it stops here, and [`Self::start_waiting`] starts it with the right
    /// drive. A guest in a call keeps its sync until the next list or start.
    fn take_guest_membership(&mut self, cx: &App) {
        let changed: Vec<Org> = self
            .home
            .read(cx)
            .orgs
            .list
            .iter()
            .filter(|listed| {
                self.guests
                    .iter()
                    .any(|guest| guest.org.id == listed.id && guest.org.member != listed.member)
                    && !self.guest_busy(&listed.id, cx)
            })
            .cloned()
            .collect();
        for listed in changed {
            if let Some(guest) = self
                .guests
                .iter_mut()
                .find(|guest| guest.org.id == listed.id)
            {
                guest.org = listed;
                guest.open = None;
            }
        }
    }

    /// The org list, the sign-in marks and the watched orgs' new chats reach the home org only.
    fn share_account_orgs(&mut self, cx: &mut Context<Self>) {
        self.take_guest_membership(cx);
        let loaded: HashSet<String> = self
            .guests
            .iter()
            .map(|guest| guest.org.id.clone())
            .collect();
        let home = self.home.read(cx);
        let (list, sign_in, live_blocked, unread) = (
            home.orgs.list.clone(),
            home.org_sign_in.clone(),
            home.org_live_blocked.clone(),
            home.org_unread.clone(),
        );
        for guest in &self.guests {
            // A guest kept open for its call keeps its own org, so it still knows who it is.
            let mut list = list.clone();
            if !list.iter().any(|org| org.id == guest.org.id) {
                list.push(guest.org.clone());
            }
            guest.state.update(cx, |state, cx| {
                state.take_org_list(list);
                state.org_sign_in = sign_in.clone();
                state.org_live_blocked = live_blocked.clone();
                for (org_id, chats) in &unread {
                    if !loaded.contains(org_id) {
                        state.org_unread.insert(org_id.clone(), chats.clone());
                    }
                }
                cx.notify();
            });
        }
    }

    /// A loaded org counts its unread chats in the account menu of every other loaded org.
    fn share_unread(&mut self, source: &Entity<AppState>, cx: &mut Context<Self>) {
        let state = source.read(cx);
        let Some(org_id) = state.org().map(|org| org.id.clone()) else {
            return;
        };
        let chats: HashSet<String> = crate::notify::unread_conversation_ids(&state.sidebar)
            .into_iter()
            .map(str::to_owned)
            .collect();
        for other in self.states().into_iter().filter(|other| other != source) {
            other.update(cx, |state, cx| {
                if state.org_unread.get(&org_id) != Some(&chats) {
                    state.org_unread.insert(org_id.clone(), chats.clone());
                    cx.notify();
                }
            });
        }
    }
}

fn leave_screen(state: &Entity<AppState>, cx: &mut App) {
    state.update(cx, |state, cx| {
        state.set_shown(false, cx);
        state.close_document(cx);
        state.close_app_page(cx);
        // The dialog's page is drawn over the window, so it may not outlive its org there.
        state.close_url_dialog(cx);
        cx.notify();
    });
}

fn take_screen(state: &Entity<AppState>, cx: &mut App) {
    state.update(cx, |state, cx| {
        state.set_shown(true, cx);
        cx.emit(AppEvent::Status);
        cx.notify();
    });
    cx.set_global(AppHandle(state.clone()));
    if let Some(center) = crate::views::shell::notification_center(cx) {
        center.update(cx, |center, cx| center.show(state, cx));
    }
}

#[cfg(test)]
fn install(home: Entity<AppState>, setup: GuestSetup, cx: &mut App) -> Entity<LoadedOrgs> {
    let accounts = crate::loaded_accounts::install(home, setup, cx);
    accounts.read(cx).orgs()[0].clone()
}

#[cfg(test)]
mod open_tests;

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use gpui_kit::{AppContext as _, TestAppContext};
    use store::Store;
    use store::account::Account;

    use super::{GuestSetup, install};
    use crate::app_state::{AppEvent, AppHandle, AppState, Mode};

    fn org(id: &str, name: &str, guest: bool) -> app_base::orgs::Org {
        app_base::orgs::Org {
            id: id.into(),
            name: name.into(),
            guest,
            member: false,
        }
    }

    #[gpui_kit::test]
    fn a_guest_org_opens_beside_the_home_org_and_leaves_after_a_refusal(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let mode = Mode {
            demo: true,
            ..Mode::default()
        };
        let guest = org("00000000-0000-4000-8000-00000000fab1", "Fabrikam", true);
        let home = cx.update(|cx| {
            cx.new(|_| {
                let mut state = AppState::new(Arc::new(Store::open_in_memory().unwrap()), mode);
                state.orgs.list = vec![org("home", "Contoso", false), guest.clone()];
                state
            })
        });
        let setup = GuestSetup {
            account: Account::named("loaded-orgs-test").unwrap(),
            mode,
            database: Some("copy.sqlite3".into()),
            start_org: Some(guest.clone()),
            #[cfg(any(target_os = "linux", target_os = "macos"))]
            browser: None,
            #[cfg(any(windows, target_os = "macos"))]
            webview: None,
            web_pages: None,
            diagnostics: Default::default(),
        };
        let orgs = cx.update(|cx| install(home.clone(), setup, cx));
        cx.run_until_parked();
        cx.update(|cx| {
            let shown = orgs.read(cx).shown().clone();
            assert_ne!(shown, home);
            assert_eq!(shown.read(cx).org(), Some(&guest));
            assert_eq!(shown.read(cx).database, Some("copy.sqlite3".into()));
            assert!(shown.read(cx).shown && !home.read(cx).shown);
        });

        let order_changes = std::rc::Rc::new(std::cell::Cell::new(0));
        let _subscription = cx.update(|cx| {
            let shown = orgs.read(cx).shown().clone();
            let seen = order_changes.clone();
            cx.subscribe(&shown, move |_, event: &AppEvent, _| {
                if matches!(event, AppEvent::RailOrder) {
                    seen.set(seen.get() + 1);
                }
            })
        });
        home.update(cx, |_, cx| cx.emit(AppEvent::RailOrder));
        cx.run_until_parked();
        assert_eq!(order_changes.get(), 1, "the org on screen hears of it");

        cx.update(|cx| {
            let shown = orgs.read(cx).shown().clone();
            assert_eq!(cx.global::<AppHandle>().0, shown);
            assert_eq!(orgs.read(cx).states().len(), 2);

            shown.update(cx, |state, cx| state.leave_guest_org(cx));
        });
        cx.run_until_parked();
        cx.update(|cx| {
            assert_eq!(*orgs.read(cx).shown(), home);
            let guest_state = orgs.read(cx).states()[1].clone();
            guest_state.update(cx, |state, cx| {
                state.apply(
                    crate::backend::BackendEvent::GuestOrgRefused(guest.id.clone()),
                    cx,
                )
            });
        });
        cx.run_until_parked();
        cx.update(|cx| {
            assert_eq!(orgs.read(cx).states(), vec![home.clone()]);
            assert!(home.read(cx).org_needs_sign_in(&guest));
            home.update(cx, |state, cx| state.switch_org(&guest, cx));
        });
        cx.run_until_parked();
        cx.update(|cx| {
            assert_eq!(orgs.read(cx).states().len(), 2);
            assert!(!home.read(cx).org_needs_sign_in(&guest));
        });
    }

    #[gpui_kit::test]
    fn the_guest_org_in_place_of_the_home_org_never_opens_twice(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let mode = Mode {
            demo: true,
            ..Mode::default()
        };
        let first = org("00000000-0000-4000-8000-00000000fab1", "Fabrikam", true);
        let second = org("00000000-0000-4000-8000-00000000fab2", "Northwind", true);
        let home = cx.update(|cx| {
            cx.new(|_| {
                let mut state = AppState::new(Arc::new(Store::open_in_memory().unwrap()), mode);
                state.orgs.list = vec![first.clone(), second.clone()];
                state.orgs.primary_guest = Some(first.id.clone());
                state.orgs.enter_guest(&first.id);
                state
            })
        });
        let setup = GuestSetup {
            account: Account::named("loaded-orgs-test").unwrap(),
            mode,
            database: None,
            start_org: Some(second.clone()),
            #[cfg(any(target_os = "linux", target_os = "macos"))]
            browser: None,
            #[cfg(any(windows, target_os = "macos"))]
            webview: None,
            web_pages: None,
            diagnostics: Default::default(),
        };
        let orgs = cx.update(|cx| install(home.clone(), setup, cx));
        cx.run_until_parked();
        let shown = cx.update(|cx| orgs.read(cx).shown().clone());
        assert_ne!(shown, home);
        shown.update(cx, |state, cx| state.switch_org(&first, cx));
        cx.run_until_parked();
        cx.update(|cx| {
            assert_eq!(*orgs.read(cx).shown(), home);
            assert_eq!(orgs.read(cx).states().len(), 2);
        });
    }

    #[gpui_kit::test]
    fn a_guest_org_switched_off_stops_and_tells_nothing_until_it_is_on_again(
        cx: &mut TestAppContext,
    ) {
        cx.update(gpui_kit::init);
        let mode = Mode {
            demo: true,
            ..Mode::default()
        };
        let guest = org("00000000-0000-4000-8000-00000000fab1", "Fabrikam", true);
        let home = cx.update(|cx| {
            cx.new(|_| {
                let mut state = AppState::new(Arc::new(Store::open_in_memory().unwrap()), mode);
                state.orgs.list = vec![org("home", "Contoso", false), guest.clone()];
                state
            })
        });
        let setup = GuestSetup {
            account: Account::named("loaded-orgs-off-test").unwrap(),
            mode,
            database: None,
            start_org: Some(guest.clone()),
            #[cfg(any(target_os = "linux", target_os = "macos"))]
            browser: None,
            #[cfg(any(windows, target_os = "macos"))]
            webview: None,
            web_pages: None,
            diagnostics: Default::default(),
        };
        let orgs = cx.update(|cx| install(home.clone(), setup, cx));
        cx.run_until_parked();
        let set = |on: bool, cx: &mut TestAppContext| {
            orgs.update(cx, |orgs, cx| orgs.set_org_on(&guest, on, cx));
            cx.run_until_parked();
        };
        set(false, cx);
        cx.update(|cx| {
            assert_eq!(orgs.read(cx).states().len(), 2, "the shown org stays on");
            assert!(home.read(cx).orgs.off.is_empty());
            home.update(cx, |state, cx| {
                let home = state.orgs.list[0].clone();
                cx.emit(AppEvent::Org(crate::org_actions::OrgRequest::Show {
                    org: home,
                    open: None,
                }));
            });
        });
        cx.run_until_parked();

        set(false, cx);
        cx.update(|cx| {
            assert_eq!(orgs.read(cx).states(), vec![home.clone()]);
            assert!(home.read(cx).switchable_orgs().is_empty());
            assert!(home.read(cx).org_unread.is_empty());
        });

        set(true, cx);
        cx.update(|cx| {
            assert_eq!(orgs.read(cx).states().len(), 2);
            assert_eq!(*orgs.read(cx).shown(), home);
            assert_eq!(home.read(cx).switchable_orgs().len(), 2);
        });

        set(false, cx);
        home.update(cx, |state, cx| state.switch_org(&guest, cx));
        cx.run_until_parked();
        cx.update(|cx| {
            assert_eq!(orgs.read(cx).shown().read(cx).org(), Some(&guest));
            assert!(home.read(cx).orgs.off.is_empty());
        });

        // The window shows another account: this one goes back to its home org.
        orgs.update(cx, |orgs, cx| orgs.set_on_screen(false, cx));
        set(false, cx);
        cx.update(|cx| {
            assert_eq!(orgs.read(cx).states(), vec![home.clone()]);
            assert_eq!(*orgs.read(cx).shown(), home);
            assert!(!home.read(cx).orgs.is_on(&guest));
        });
    }

    #[gpui_kit::test]
    fn bulk_delete_org_switch_cancels_the_old_preflight_even_when_returning(
        cx: &mut TestAppContext,
    ) {
        use std::sync::atomic::{AtomicBool, Ordering};

        cx.update(gpui_kit::init);
        let mode = Mode {
            demo: true,
            ..Mode::default()
        };
        let guest = org("00000000-0000-4000-8000-00000000fab1", "Fabrikam", true);
        let home = cx.update(|cx| {
            cx.new(|_| {
                let mut state = AppState::new(Arc::new(Store::open_in_memory().unwrap()), mode);
                state.orgs.list = vec![org("home", "Contoso", false), guest.clone()];
                state
            })
        });
        let setup = GuestSetup {
            account: Account::named("loaded-orgs-test").unwrap(),
            mode,
            database: Some("copy.sqlite3".into()),
            start_org: Some(guest.clone()),
            #[cfg(any(target_os = "linux", target_os = "macos"))]
            browser: None,
            #[cfg(any(windows, target_os = "macos"))]
            webview: None,
            web_pages: None,
            diagnostics: Default::default(),
        };
        let orgs = cx.update(|cx| install(home.clone(), setup, cx));
        cx.run_until_parked();
        cx.update(|cx| {
            let shown = orgs.read(cx).shown().clone();
            assert_ne!(shown, home);
            let epoch = shown.read(cx).org_visibility_epoch();
            let pending = Arc::new(AtomicBool::new(false));
            let second = Arc::new(AtomicBool::new(false));
            shown.update(cx, |state, _| {
                assert!(state.register_org_leave_cancellation(epoch, &pending));
                assert!(state.register_org_leave_cancellation(epoch, &second));
            });
            orgs.update(cx, |orgs, cx| orgs.show_state(home.clone(), None, true, cx));
            // No render, Status callback or background poll is needed.
            assert!(pending.load(Ordering::Acquire));
            assert!(second.load(Ordering::Acquire));
            assert!(!shown.read(cx).shown);
            let hidden = Arc::new(AtomicBool::new(false));
            shown.update(cx, |state, _| {
                assert!(!state.register_org_leave_cancellation(epoch, &hidden));
            });
            assert!(hidden.load(Ordering::Acquire));
            orgs.update(cx, |orgs, cx| {
                orgs.show_state(shown.clone(), None, true, cx)
            });
            assert!(shown.read(cx).shown);
            let current_epoch = shown.read(cx).org_visibility_epoch();
            assert_ne!(current_epoch, epoch);
            let stale = Arc::new(AtomicBool::new(false));
            let new_batch = Arc::new(AtomicBool::new(false));
            shown.update(cx, |state, _| {
                assert!(!state.register_org_leave_cancellation(epoch, &stale));
                assert!(state.register_org_leave_cancellation(current_epoch, &new_batch));
            });
            assert!(stale.load(Ordering::Acquire));
            assert!(pending.load(Ordering::Acquire));
            assert!(!new_batch.load(Ordering::Acquire));
        });
    }

    #[gpui_kit::test]
    fn an_open_guest_org_that_removed_the_account_closes_and_leaves_the_list(
        cx: &mut TestAppContext,
    ) {
        cx.update(gpui_kit::init);
        let mode = Mode {
            demo: true,
            ..Mode::default()
        };
        let guest = org("00000000-0000-4000-8000-00000000fab1", "Fabrikam", true);
        let home = cx.update(|cx| {
            cx.new(|_| {
                let mut state = AppState::new(Arc::new(Store::open_in_memory().unwrap()), mode);
                state.orgs.list = vec![org("home", "Contoso", false), guest.clone()];
                state
            })
        });
        let setup = GuestSetup {
            account: Account::named("loaded-orgs-test").unwrap(),
            mode,
            database: Some("copy.sqlite3".into()),
            start_org: Some(guest.clone()),
            #[cfg(any(target_os = "linux", target_os = "macos"))]
            browser: None,
            #[cfg(any(windows, target_os = "macos"))]
            webview: None,
            web_pages: None,
            diagnostics: Default::default(),
        };
        let orgs = cx.update(|cx| install(home.clone(), setup, cx));
        cx.run_until_parked();
        cx.update(|cx| {
            let shown = orgs.read(cx).shown().clone();
            assert_eq!(shown.read(cx).org(), Some(&guest));
            // A call holds the org open until it ends, whatever the backend says next.
            let (handle, _control) = calling::call_channel();
            let call = crate::call::ActiveCall::new(
                1,
                crate::call::CallModel::meeting("Standup", false),
                handle.commands,
                None,
                handle.video,
            );
            shown.update(cx, |state, cx| {
                state.call = Some(call);
                state.apply(crate::backend::BackendEvent::OrgGone(guest.id.clone()), cx)
            });
            // The watch of the home org may report it too: the home list drops it at once.
            home.update(cx, |state, cx| {
                state.apply(crate::backend::BackendEvent::OrgGone(guest.id.clone()), cx)
            });
        });
        cx.run_until_parked();
        cx.update(|cx| {
            assert_eq!(orgs.read(cx).states().len(), 2);
            assert_eq!(home.read(cx).orgs.list, [org("home", "Contoso", false)]);
            let shown = orgs.read(cx).shown().clone();
            assert_eq!(shown.read(cx).org(), Some(&guest));
            shown.update(cx, |state, cx| {
                state.call = None;
                cx.emit(crate::app_state::AppEvent::Call);
            });
        });
        cx.executor()
            .advance_clock(std::time::Duration::from_secs(2));
        cx.run_until_parked();
        cx.update(|cx| {
            assert_eq!(*orgs.read(cx).shown(), home);
            assert_eq!(orgs.read(cx).states(), vec![home.clone()]);
            assert_eq!(home.read(cx).orgs.list, [org("home", "Contoso", false)]);
            assert!(!home.read(cx).org_needs_sign_in(&guest));
        });
    }

    #[gpui_kit::test]
    fn refused_guest_waits_for_held_call_and_removal_withdraws_presence(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let mode = Mode {
            demo: true,
            ..Mode::default()
        };
        let guest = org("00000000-0000-4000-8000-00000000fab2", "Fabrikam", true);
        let (home_presence, home_rx) = state::call::actions::CallPresenceHandle::new();
        let (guest_presence, guest_rx) = state::call::actions::CallPresenceHandle::new();
        let home = cx.update(|cx| {
            cx.new(|_| {
                let mut state = AppState::new(Arc::new(Store::open_in_memory().unwrap()), mode);
                state.orgs.list = vec![org("home", "Contoso", false), guest.clone()];
                state.set_call_presence(home_presence);
                state
            })
        });
        let setup = GuestSetup {
            account: Account::named("loaded-orgs-presence-test").unwrap(),
            mode,
            database: None,
            start_org: Some(guest.clone()),
            #[cfg(any(target_os = "linux", target_os = "macos"))]
            browser: None,
            #[cfg(any(windows, target_os = "macos"))]
            webview: None,
            web_pages: None,
            diagnostics: Default::default(),
        };
        let orgs = cx.update(|cx| install(home.clone(), setup, cx));
        cx.run_until_parked();

        let (cmd_tx, _cmd_rx) = tokio::sync::mpsc::unbounded_channel();
        let (upd_tx, _upd_rx) = tokio::sync::mpsc::unbounded_channel();
        cx.update(|cx| {
            let guest_state = orgs.read(cx).states()[1].clone();
            guest_state.update(cx, |state, cx| {
                state.set_call_presence(guest_presence);
                let mut model =
                    crate::call::CallModel::people("Bea", &[("8:orgid:bea".into(), "Bea".into())]);
                model.apply(calling::CallUpdate::State(calling::CallState::Connected {
                    since: std::time::Instant::now(),
                }));
                model.apply(calling::CallUpdate::Hold(calling::HoldState::Local));
                state.held_call = Some(crate::call::ActiveCall::new(
                    1,
                    model,
                    cmd_tx,
                    None,
                    calling::VideoHub::new(upd_tx),
                ));
                state.sync_call_presence();
                assert_eq!(*guest_rx.borrow(), chatsvc::EndpointPresence::InACall);
                assert_eq!(*home_rx.borrow(), chatsvc::EndpointPresence::Available);

                // Refusal while only a held call remains must wait for the held call to finish.
                state.apply(
                    crate::backend::BackendEvent::GuestOrgRefused(guest.id.clone()),
                    cx,
                );
            });
        });
        cx.run_until_parked();
        cx.update(|cx| {
            assert_eq!(orgs.read(cx).states().len(), 2);
            assert_eq!(*guest_rx.borrow(), chatsvc::EndpointPresence::InACall);
            assert_eq!(*home_rx.borrow(), chatsvc::EndpointPresence::Available);

            // Removing the guest withdraws its presence back to Available without affecting home.
            let guest_state = orgs.read(cx).states()[1].clone();
            guest_state.update(cx, |_, cx| {
                cx.emit(crate::app_state::AppEvent::Org(
                    crate::org_actions::OrgRequest::Refused(guest.id.clone()),
                ));
            });
        });
        cx.run_until_parked();
        cx.update(|cx| {
            assert_eq!(orgs.read(cx).states(), vec![home.clone()]);
            assert_eq!(*guest_rx.borrow(), chatsvc::EndpointPresence::Available);
            assert_eq!(*home_rx.borrow(), chatsvc::EndpointPresence::Available);
        });
    }

    #[gpui_kit::test]
    fn a_guest_org_whose_cache_cannot_be_opened_leaves_the_home_org_open(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let folder = tempfile::tempdir().unwrap();
        let guest = org("00000000-0000-4000-8000-00000000fab1", "Fabrikam", true);
        let mut orgs = app_base::orgs::Orgs {
            active: None,
            list: vec![org("home", "Contoso", false), guest.clone()],
            ..Default::default()
        };
        let listed = orgs.clone();
        orgs.activate(&guest);
        std::fs::write(folder.path().join(orgs.database_file()), [b'x'; 8192]).unwrap();
        let home = cx.update(|cx| {
            cx.new(|_| {
                let store = Arc::new(Store::open_in_memory().unwrap());
                let mut state = AppState::new(store, Mode::default());
                state.database = Some(folder.path().join("cache.sqlite3"));
                state.orgs = listed;
                state
            })
        });
        let setup = GuestSetup {
            account: Account::named("loaded-orgs-cache-test").unwrap(),
            mode: Mode::default(),
            database: Some(folder.path().join("cache.sqlite3")),
            // It was open when the app quit.
            start_org: Some(guest.clone()),
            #[cfg(any(target_os = "linux", target_os = "macos"))]
            browser: None,
            #[cfg(any(windows, target_os = "macos"))]
            webview: None,
            web_pages: None,
            diagnostics: Default::default(),
        };
        let orgs = cx.update(|cx| install(home.clone(), setup, cx));
        cx.run_until_parked();
        cx.update(|cx| {
            assert_eq!(*orgs.read(cx).shown(), home);
            assert_eq!(orgs.read(cx).states(), vec![home.clone()]);
            let notice = home.read(cx).notice.as_ref().unwrap();
            assert!(notice.text.contains("Fabrikam"), "{}", notice.text);
            home.update(cx, |state, cx| {
                state.dismiss_notice(cx);
                state.switch_org(&guest, cx);
            });
        });
        cx.run_until_parked();
        cx.update(|cx| {
            assert_eq!(*orgs.read(cx).shown(), home);
            assert!(home.read(cx).notice.is_some());
        });
    }
}
