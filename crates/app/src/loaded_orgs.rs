//! The orgs of one loaded account: the home org's state, every guest org opened so far, and the
//! one the account shows. Switching shows another org's views in place; the others keep syncing
//! behind it and stay loaded until the app quits.

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::Arc;

use app_base::orgs::Org;
use gpui_kit::*;
use store::Store;
use store::account::Account;

use crate::account_session::{self, SessionEvents};
use crate::app_state::{AppEvent, AppState, Mode, WebViewProfile};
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
    #[cfg(windows)]
    pub task_dialog_host: Option<Arc<webview::WebViewTransport>>,
    pub inline_video: Option<WebViewProfile>,
    pub diagnostics: app_base::diagnostics::SessionDiagnostics,
}

impl GuestSetup {
    fn open_state(&self, org: &Org, home: &Entity<AppState>, cx: &mut App) -> Entity<AppState> {
        let home = home.read(cx);
        let mut orgs = home.orgs.clone();
        let (org_unread, org_sign_in) = (home.org_unread.clone(), home.org_sign_in.clone());
        let org_live_blocked = home.org_live_blocked.clone();
        let (home_store, home_report_dir) = (home.store.clone(), home.call_report_dir.clone());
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
            account_session::open_store(&path, &self.account)
        };
        store.take_app_settings_from(home_store);
        cx.new(|_| {
            let mut state = AppState::new(Arc::new(store), self.mode);
            state.account = self.account.clone();
            state.database = self.database.clone();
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
            #[cfg(windows)]
            {
                state.browser = self
                    .task_dialog_host
                    .clone()
                    .map(crate::webview_sign_in::WebViewSignIn::control);
                state.task_dialog_host = self.task_dialog_host.clone();
            }
            state.inline_video = self.inline_video.clone();
            state.call_report_dir = home_report_dir;
            state.diagnostics = self.diagnostics.clone();
            state
        })
    }
}

struct Guest {
    org: Org,
    state: Entity<AppState>,
    _subscription: Subscription,
    /// Its sync; empty until the home org signed in, and in the demo.
    open: Option<OpenOrg>,
    /// Its sync's events on their way to `state`.
    events: Option<Task<()>>,
}

/// How often a guest org that removed the account is checked for the end of its call.
const GONE_POLL: std::time::Duration = std::time::Duration::from_secs(1);

pub struct LoadedOrgs {
    setup: GuestSetup,
    home: Entity<AppState>,
    guests: Vec<Guest>,
    shown: Entity<AppState>,
    /// Guest orgs that removed the account while they held a call: they close when it ends.
    gone_after_call: HashSet<String>,
    /// The account closed: no guest org syncs again.
    stopped: bool,
    _subscription: Subscription,
}

pub enum LoadedOrgsEvent {
    /// The account shows another org, or should open `open` in the one it shows. `asked` when
    /// the user or a link asked for it, which also shows the account.
    Shown {
        open: Option<OpenTarget>,
        asked: bool,
    },
    /// A guest org opened beside the home org.
    Opened(Entity<AppState>),
    /// A guest org was stopped; its views go.
    Closed(Entity<AppState>),
    /// An org's call started or ended.
    Call,
    /// `state` takes a call: every other org hangs up.
    HangUpElsewhere(Entity<AppState>),
    /// An org's unread chats changed.
    Unread,
    /// The home org learned who is signed in.
    Identity,
}

impl EventEmitter<LoadedOrgsEvent> for LoadedOrgs {}

impl LoadedOrgs {
    pub fn new(home: Entity<AppState>, setup: GuestSetup, cx: &mut Context<Self>) -> Self {
        LoadedOrgs {
            setup,
            home: home.clone(),
            guests: Vec::new(),
            shown: home.clone(),
            gone_after_call: HashSet::new(),
            stopped: false,
            _subscription: cx.subscribe(&home, LoadedOrgs::on_state_event),
        }
    }

    /// Shows the guest org the window showed last time, if any.
    pub fn show_start_org(&mut self, cx: &mut Context<Self>) {
        if let Some(org) = self.setup.start_org.clone() {
            self.show(&org, None, false, cx);
        }
    }

    /// Shows the home org, without showing the account: the org it showed was turned off. Saved
    /// as the org shown last at once, so an account behind the window does not start in it.
    pub fn show_home(&mut self, cx: &mut Context<Self>) {
        if self.shown == self.home {
            return;
        }
        let home = self.home.read(cx);
        if !home.mode.demo
            && let Some(path) = app_base::orgs::Orgs::path(&home.account)
            && let Err(error) = home.orgs.save(&path)
        {
            home.diagnostics.record(format!("orgs: not saved: {error}"));
        }
        let home = self.home.clone();
        self.show_state(home, None, false, cx);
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
            AppEvent::Org(OrgRequest::Show {
                org,
                open_conversation,
            }) => self.show(org, open_conversation.clone(), true, cx),
            AppEvent::Org(OrgRequest::Refused(tenant_id)) => self.leave_refused(tenant_id, cx),
            AppEvent::Org(OrgRequest::Gone(tenant_id)) => self.leave_gone(tenant_id, cx),
            AppEvent::Org(OrgRequest::HangUpElsewhere) => {
                cx.emit(LoadedOrgsEvent::HangUpElsewhere(state));
            }
            AppEvent::Status | AppEvent::OrgMessage(_) if state == self.home => {
                self.share_account_orgs(cx);
                self.start_waiting(cx);
                cx.emit(LoadedOrgsEvent::Unread);
            }
            AppEvent::Sidebar => {
                self.share_unread(&state, cx);
                cx.emit(LoadedOrgsEvent::Unread);
            }
            AppEvent::Call => cx.emit(LoadedOrgsEvent::Call),
            AppEvent::Directory if state == self.home => cx.emit(LoadedOrgsEvent::Identity),
            _ => {}
        }
    }

    fn show(
        &mut self,
        org: &Org,
        open_conversation: Option<String>,
        asked: bool,
        cx: &mut Context<Self>,
    ) {
        let mut orgs = self.home.read(cx).orgs.clone();
        orgs.activate(org);
        // An org that is not a guest tenant (any more) is the home org: never its cache twice.
        let target = if orgs.active_guest().is_none() {
            self.home.clone()
        } else if let Some(guest) = self.guests.iter().find(|guest| guest.org.id == org.id) {
            guest.state.clone()
        } else {
            self.open_guest(org, cx)
        };
        // A chat of a guest org that is no longer listed (a notification from before) is not
        // looked up in the home org.
        let open_conversation = open_conversation.filter(|_| !org.guest || target != self.home);
        self.show_state(
            target,
            open_conversation.map(OpenTarget::Conversation),
            asked,
            cx,
        );
    }

    fn show_state(
        &mut self,
        target: Entity<AppState>,
        open: Option<OpenTarget>,
        asked: bool,
        cx: &mut Context<Self>,
    ) {
        self.shown = target;
        cx.emit(LoadedOrgsEvent::Shown { open, asked });
        cx.notify();
    }

    fn open_guest(&mut self, org: &Org, cx: &mut Context<Self>) -> Entity<AppState> {
        // Its own sync tells again when it needs a sign-in.
        self.home.update(cx, |state, _| {
            state.org_sign_in.remove(&org.id);
            state.org_live_blocked.remove(&org.id);
        });
        let state = self.setup.open_state(org, &self.home, cx);
        app_calendar_state::calendar(&state, cx);
        crate::agent_api::watch(&state, cx);
        if self.setup.mode.demo {
            crate::demo::start_guest_session(&state, cx);
            // The same person as in the home org, which a named demo account may have renamed.
            let (email, me) = {
                let home = self.home.read(cx);
                (home.own_email.clone(), home.directory.me.clone())
            };
            state.update(cx, |state, _| {
                state.own_email = email;
                state.directory.me = me;
            });
        }
        cx.emit(LoadedOrgsEvent::Opened(state.clone()));
        self.guests.push(Guest {
            org: org.clone(),
            state: state.clone(),
            _subscription: cx.subscribe(&state, Self::on_state_event),
            open: None,
            events: None,
        });
        self.share_account_orgs(cx);
        self.start_waiting(cx);
        let home = self.home.clone();
        self.share_unread(&home, cx);
        self.share_unread(&state, cx);
        cx.emit(LoadedOrgsEvent::Call);
        cx.emit(LoadedOrgsEvent::Unread);
        state
    }

    /// No guest org syncs again: the account closes. Their syncs stop when the returned orgs
    /// drop; their events no longer arrive.
    #[must_use]
    pub fn stop(&mut self) -> Vec<OpenOrg> {
        self.stopped = true;
        self.guests
            .iter_mut()
            .filter_map(|guest| {
                guest.events = None;
                guest.open.take()
            })
            .collect()
    }

    /// Whether [`Self::stop`] ran.
    #[cfg(test)]
    pub fn stopped(&self) -> bool {
        self.stopped
    }

    /// Every open guest org syncs with `task`.
    #[cfg(test)]
    pub fn run_guests(&mut self, task: tokio::task::AbortHandle) {
        for guest in &mut self.guests {
            guest.open = Some(OpenOrg::running(task.clone()));
        }
    }

    /// Starts the sync of every guest org opened before the home org signed in.
    fn start_waiting(&mut self, cx: &mut Context<Self>) {
        if self.setup.mode.demo || self.stopped {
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
                #[cfg(windows)]
                self.setup
                    .task_dialog_host
                    .clone()
                    .map(crate::webview_sign_in::WebViewSignIn::control),
            ) {
                guest.events = Some(events.forward(guest.state.downgrade(), cx));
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
        cx.emit(LoadedOrgsEvent::Closed(guest.state.clone()));
        for state in self.states() {
            state.update(cx, |state, _| {
                state.org_unread.remove(tenant_id);
            });
        }
        cx.emit(LoadedOrgsEvent::Unread);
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

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use gpui_kit::{AppContext as _, TestAppContext};
    use store::Store;
    use store::account::Account;

    use super::{GuestSetup, LoadedOrgs};
    use crate::app_state::{AppState, Mode};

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
            #[cfg(windows)]
            task_dialog_host: None,
            inline_video: None,
            diagnostics: Default::default(),
        };
        let orgs = cx.update(|cx| {
            let orgs = cx.new(|cx| LoadedOrgs::new(home.clone(), setup, cx));
            orgs.update(cx, |orgs, cx| orgs.show_start_org(cx));
            orgs
        });
        cx.run_until_parked();
        cx.update(|cx| {
            let shown = orgs.read(cx).shown().clone();
            assert_ne!(shown, home);
            assert_eq!(shown.read(cx).org(), Some(&guest));
            assert_eq!(shown.read(cx).database, Some("copy.sqlite3".into()));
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
            home.update(cx, |state, cx| state.switch_org(&guest, None, cx));
        });
        cx.run_until_parked();
        cx.update(|cx| {
            assert_eq!(orgs.read(cx).states().len(), 2);
            assert!(!home.read(cx).org_needs_sign_in(&guest));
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
            #[cfg(windows)]
            task_dialog_host: None,
            inline_video: None,
            diagnostics: Default::default(),
        };
        let orgs = cx.update(|cx| {
            let orgs = cx.new(|cx| LoadedOrgs::new(home.clone(), setup, cx));
            orgs.update(cx, |orgs, cx| orgs.show_start_org(cx));
            orgs
        });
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
            #[cfg(windows)]
            task_dialog_host: None,
            inline_video: None,
            diagnostics: Default::default(),
        };
        let orgs = cx.update(|cx| {
            let orgs = cx.new(|cx| LoadedOrgs::new(home.clone(), setup, cx));
            orgs.update(cx, |orgs, cx| orgs.show_start_org(cx));
            orgs
        });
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
}
