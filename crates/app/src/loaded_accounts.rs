//! The accounts loaded in the window, each with its orgs, and the one the window shows. The rules
//! that span accounts live here: one call at a time, the call windows and call sounds following
//! the org that holds the call, and which org the app-wide parts point at.

#[cfg(any(target_os = "linux", target_os = "macos"))]
use std::sync::{Arc, Mutex};

use app_base::presence_link;
use gpui_kit::*;

use crate::account_session::AccountSession;
use crate::app_state::{AppHandle, AppState};
use crate::loaded_orgs::{LoadedOrgs, LoadedOrgsEvent};
use crate::views::shell::{AppShell, OpenTarget, Startup};

/// What quitting undoes for every loaded account, after the app loop ended.
#[derive(Clone, Default)]
pub struct OnExit {
    /// Shared by every account's presence links, so they unregister together.
    pub presence: presence_link::Unregister,
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    browsers: Arc<Mutex<Vec<crate::linux_browser::BrowserHost>>>,
}

impl OnExit {
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    pub fn stop_browsers(&self) {
        let browsers = match self.browsers.lock() {
            Ok(browsers) => browsers.clone(),
            Err(_) => return,
        };
        for browser in browsers {
            browser.stop();
        }
    }
}

struct LoadedAccount {
    orgs: Entity<LoadedOrgs>,
    /// Chats with new messages across the account's orgs, for the account menu.
    unread: usize,
    _subscription: Subscription,
}

pub struct LoadedAccounts {
    accounts: Vec<LoadedAccount>,
    shown: usize,
    /// The org the window shows: the shown account's shown org.
    window: Option<Entity<AppState>>,
    on_exit: OnExit,
}

pub enum LoadedAccountsEvent {
    /// The window shows another org, or should open `open` in the one it shows.
    Shown { open: Option<OpenTarget> },
    /// A guest org was stopped; its views go.
    Closed(Entity<AppState>),
}

impl EventEmitter<LoadedAccountsEvent> for LoadedAccounts {}

struct LoadedAccountsHandle(Entity<LoadedAccounts>);

impl Global for LoadedAccountsHandle {}

pub fn install(on_exit: OnExit, cx: &mut App) -> Entity<LoadedAccounts> {
    let accounts = cx.new(|_| LoadedAccounts {
        accounts: Vec::new(),
        shown: 0,
        window: None,
        on_exit,
    });
    cx.set_global(LoadedAccountsHandle(accounts.clone()));
    accounts
}

pub fn handle(cx: &App) -> Option<Entity<LoadedAccounts>> {
    cx.try_global::<LoadedAccountsHandle>()
        .map(|handle| handle.0.clone())
}

/// Every loaded org of every account: each account's home org first, then its guest orgs.
pub fn all_states(cx: &App) -> Vec<Entity<AppState>> {
    handle(cx).map_or_else(Vec::new, |accounts| accounts.read(cx).states(cx))
}

/// Every loaded account's home org: rings and meeting reminders come from these.
pub fn homes(cx: &App) -> Vec<Entity<AppState>> {
    handle(cx).map_or_else(Vec::new, |accounts| accounts.read(cx).homes(cx))
}

/// The loaded org that holds the call, if one does.
pub fn call_holder(cx: &App) -> Option<Entity<AppState>> {
    all_states(cx)
        .into_iter()
        .find(|state| state.read(cx).call.is_some())
}

/// The org a quit or a sign-out asks about: the one that holds the call, else the shown one.
pub fn call_or_shown(cx: &App) -> Option<Entity<AppState>> {
    call_holder(cx).or_else(|| handle(cx)?.read(cx).shown(cx))
}

impl LoadedAccounts {
    /// Loads a started session's account beside the others: its home org's state, its events
    /// and its orgs. The first account is the one the window shows.
    pub fn open(
        &mut self,
        session: AccountSession,
        configure: impl FnOnce(&mut AppState),
        cx: &mut Context<Self>,
    ) -> Entity<AppState> {
        let mode = session.mode;
        let first = self.accounts.is_empty();
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        if let Some(browser) = session.browser()
            && let Ok(mut browsers) = self.on_exit.browsers.lock()
        {
            browsers.push(browser);
        }
        let setup = session.guests();
        let store = session.store.clone();
        let mut events = None;
        let home = cx.new(|_| {
            let mut state = AppState::new(store, mode);
            events = session.connect(&mut state);
            configure(&mut state);
            state.shown = first;
            state
        });
        if mode.demo {
            crate::demo::start_session(&home, cx);
        }
        if let Some(events) = events {
            events.forward(home.clone(), cx);
        }
        let orgs = cx.new(|cx| LoadedOrgs::new(home.clone(), setup, cx));
        self.accounts.push(LoadedAccount {
            orgs: orgs.clone(),
            unread: 0,
            _subscription: cx.subscribe(&orgs, Self::on_orgs_event),
        });
        if first {
            self.window = Some(home.clone());
        } else if let Some(center) = crate::views::shell::notification_center(cx) {
            center.update(cx, |center, cx| center.watch_account(&home, cx));
        }
        orgs.update(cx, |orgs, cx| orgs.show_start_org(cx));
        self.count_unread(&orgs, cx);
        self.follow_call(cx);
        home
    }

    /// Shows the account at `index`, in the org it showed last.
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn show(&mut self, index: usize, cx: &mut Context<Self>) {
        if index >= self.accounts.len() {
            return;
        }
        self.shown = index;
        self.show_window(None, cx);
    }

    /// Chats with new messages across the orgs of the account at `index`.
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn unread(&self, index: usize) -> usize {
        self.accounts.get(index).map_or(0, |loaded| loaded.unread)
    }

    pub fn shown(&self, cx: &App) -> Option<Entity<AppState>> {
        let loaded = self.accounts.get(self.shown)?;
        Some(loaded.orgs.read(cx).shown().clone())
    }

    pub fn states(&self, cx: &App) -> Vec<Entity<AppState>> {
        self.accounts
            .iter()
            .flat_map(|loaded| loaded.orgs.read(cx).states())
            .collect()
    }

    pub fn homes(&self, cx: &App) -> Vec<Entity<AppState>> {
        self.accounts
            .iter()
            .map(|loaded| loaded.orgs.read(cx).home().clone())
            .collect()
    }

    fn on_orgs_event(
        &mut self,
        orgs: Entity<LoadedOrgs>,
        event: &LoadedOrgsEvent,
        cx: &mut Context<Self>,
    ) {
        match event {
            LoadedOrgsEvent::Shown { open, asked } => {
                let Some(index) = self.accounts.iter().position(|loaded| loaded.orgs == orgs)
                else {
                    return;
                };
                if *asked {
                    self.shown = index;
                }
                if index == self.shown {
                    self.show_window(open.clone(), cx);
                }
            }
            LoadedOrgsEvent::Opened(state) => {
                if let Some(center) = crate::views::shell::notification_center(cx) {
                    center.update(cx, |center, cx| center.watch_org(state, cx));
                }
            }
            LoadedOrgsEvent::Closed(state) => {
                if let Some(center) = crate::views::shell::notification_center(cx) {
                    center.update(cx, |center, _| center.forget_org(state));
                }
                cx.emit(LoadedAccountsEvent::Closed(state.clone()));
                crate::views::shell::forget_org_parts(state, cx);
            }
            LoadedOrgsEvent::Call => self.follow_call(cx),
            LoadedOrgsEvent::HangUpElsewhere(taker) => {
                for other in self.states(cx).into_iter().filter(|other| other != taker) {
                    other.update(cx, |state, cx| {
                        if state.call.is_some() {
                            state.leave_call(cx);
                        }
                    });
                }
            }
            LoadedOrgsEvent::Unread => self.count_unread(&orgs, cx),
        }
    }

    fn show_window(&mut self, open: Option<OpenTarget>, cx: &mut Context<Self>) {
        let Some(target) = self.shown(cx) else {
            return;
        };
        if self.window.as_ref() != Some(&target) {
            if let Some(previous) = self.window.replace(target.clone()) {
                previous.update(cx, |state, cx| {
                    state.set_shown(false);
                    cx.notify();
                });
            }
            target.update(cx, |state, cx| {
                state.set_shown(true);
                cx.emit(crate::app_state::AppEvent::Status);
                cx.notify();
            });
            cx.set_global(AppHandle(target.clone()));
            if let Some(center) = crate::views::shell::notification_center(cx) {
                center.update(cx, |center, cx| center.show(&target, cx));
            }
        }
        cx.emit(LoadedAccountsEvent::Shown { open });
        cx.notify();
    }

    /// One call at a time across accounts and orgs: the others refuse a second one, and the call
    /// windows and call sounds follow the org that holds the call, else the shown account's home.
    pub(crate) fn follow_call(&mut self, cx: &mut Context<Self>) {
        let states = self.states(cx);
        let holder = states
            .iter()
            .find(|state| state.read(cx).call.is_some())
            .cloned();
        for state in &states {
            let elsewhere = holder.as_ref().is_some_and(|holder| holder != state);
            state.update(cx, |state, _| state.call_elsewhere = elsewhere);
        }
        let Some(target) = holder.or_else(|| {
            let loaded = self.accounts.get(self.shown)?;
            Some(loaded.orgs.read(cx).home().clone())
        }) else {
            return;
        };
        if let Some(center) = crate::views::shell::notification_center(cx) {
            center.update(cx, |center, cx| center.follow_call(&target, cx));
        }
        if let Some(windows) = crate::views::shell::call_windows(cx) {
            windows.update(cx, |windows, _| windows.follow(&target));
        }
        #[cfg(target_os = "macos")]
        crate::mac_terminate::note_calls(&target, cx);
    }

    fn count_unread(&mut self, orgs: &Entity<LoadedOrgs>, cx: &mut Context<Self>) {
        let home = orgs.read(cx).home().read(cx);
        let home_org = home.org().map(|org| org.id.clone());
        let unread = crate::notify::unread_conversation_ids(&home.sidebar).len()
            + home
                .org_unread
                .iter()
                .filter(|(org_id, _)| Some(*org_id) != home_org.as_ref())
                .map(|(_, chats)| chats.len())
                .sum::<usize>();
        if let Some(loaded) = self.accounts.iter_mut().find(|loaded| loaded.orgs == *orgs)
            && loaded.unread != unread
        {
            loaded.unread = unread;
            cx.notify();
        }
    }
}

/// The main window's root: the shown org's views. Each org keeps its own views once shown, so
/// switching back finds its chat, scroll position and drafts as they were.
pub struct MainRoot {
    shells: Vec<(Entity<AppState>, Entity<AppShell>)>,
    shown: Entity<AppShell>,
    _subscription: Subscription,
}

impl MainRoot {
    pub fn new(
        open_target: Option<OpenTarget>,
        startup: Startup,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> MainRoot {
        let accounts = handle(cx).expect("loaded accounts are installed before the main window");
        let state = accounts
            .read(cx)
            .shown(cx)
            .expect("an account is loaded before the main window");
        let shell = cx.new(|cx| AppShell::new(state.clone(), open_target, startup, window, cx));
        accounts.update(cx, |accounts, cx| accounts.follow_call(cx));
        let root = MainRoot {
            shells: vec![(state, shell.clone())],
            shown: shell,
            _subscription: cx.subscribe_in(&accounts, window, Self::on_accounts_event),
        };
        root.claim_close(window, cx);
        root
    }

    fn on_accounts_event(
        &mut self,
        accounts: &Entity<LoadedAccounts>,
        event: &LoadedAccountsEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            LoadedAccountsEvent::Shown { open } => {
                let state = accounts
                    .read(cx)
                    .shown(cx)
                    .expect("an account is loaded before the main window");
                let known = self
                    .shells
                    .iter()
                    .find(|(known, _)| *known == state)
                    .map(|(_, shell)| shell.clone());
                let shell = match known {
                    Some(shell) => {
                        shell.update(cx, |shell, cx| {
                            shell.take_focus(window, cx);
                            if let Some(open) = open.clone() {
                                shell.open_later(open, cx);
                            }
                        });
                        shell
                    }
                    None => {
                        let shell = cx.new(|cx| {
                            AppShell::new(
                                state.clone(),
                                open.clone(),
                                Startup::default(),
                                window,
                                cx,
                            )
                        });
                        self.shells.push((state, shell.clone()));
                        self.claim_close(window, cx);
                        shell
                    }
                };
                self.shown = shell;
                cx.notify();
            }
            LoadedAccountsEvent::Closed(state) => self.shells.retain(|(known, _)| known != state),
        }
    }

    /// The platform keeps one close handler per window, the last one set: every new shell sets its
    /// own, so the root sets it again for whichever shell it shows.
    fn claim_close(&self, window: &mut Window, cx: &mut Context<Self>) {
        let root = cx.weak_entity();
        window.on_window_should_close(cx, move |window, cx| {
            root.update(cx, |root, cx| {
                root.shown
                    .update(cx, |shell, cx| shell.may_close(window, cx))
            })
            .unwrap_or(true)
        });
    }
}

impl Render for MainRoot {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div().size_full().child(self.shown.clone())
    }
}

#[cfg(test)]
mod tests {
    use crate::call::{ActiveCall, CallModel};
    use app_base::orgs::Org;
    use calling::{CallCommand, CallControl, call_channel};
    use gpui_kit::{AppContext as _, Entity, TestAppContext};
    use store::account::Account;

    use super::{LoadedAccounts, OnExit, install};
    use crate::Arguments;
    use crate::account_session::AccountSession;
    use crate::app_state::{AppEvent, AppHandle, AppState};
    use crate::org_actions::OrgRequest;

    fn open(
        accounts: &Entity<LoadedAccounts>,
        name: &str,
        cx: &mut TestAppContext,
    ) -> Entity<AppState> {
        let arguments = Arguments {
            demo: true,
            ..Arguments::default()
        };
        let account = Account::named(name).unwrap();
        let session = AccountSession::open(account, &arguments, Default::default());
        cx.update(|cx| accounts.update(cx, |accounts, cx| accounts.open(session, |_| {}, cx)))
    }

    fn guest(home: &Entity<AppState>, cx: &mut TestAppContext) -> Org {
        cx.update(|cx| {
            home.read(cx)
                .orgs
                .list
                .iter()
                .find(|org| org.guest)
                .cloned()
                .expect("the demo has guest orgs")
        })
    }

    fn start_call(state: &Entity<AppState>, cx: &mut TestAppContext) -> CallControl {
        let (handle, control) = call_channel();
        let call = ActiveCall::new(
            1,
            CallModel::meeting("Standup", false),
            handle.commands,
            None,
            handle.video,
        );
        cx.update(|cx| {
            state.update(cx, |state, cx| {
                state.call = Some(call);
                cx.emit(AppEvent::Call);
            })
        });
        cx.run_until_parked();
        control
    }

    fn two_accounts(
        cx: &mut TestAppContext,
    ) -> (Entity<LoadedAccounts>, Entity<AppState>, Entity<AppState>) {
        cx.update(gpui_kit::init);
        let accounts = cx.update(|cx| install(OnExit::default(), cx));
        let first = open(&accounts, "loaded-accounts-first", cx);
        let second = open(&accounts, "loaded-accounts-second", cx);
        cx.run_until_parked();
        (accounts, first, second)
    }

    #[gpui_kit::test]
    fn the_first_account_is_shown_and_a_later_one_waits_behind_it(cx: &mut TestAppContext) {
        let (accounts, first, second) = two_accounts(cx);
        cx.update(|cx| {
            assert_eq!(accounts.read(cx).shown(cx), Some(first.clone()));
            assert!(first.read(cx).shown && !second.read(cx).shown);
            assert_eq!(
                accounts.read(cx).homes(cx),
                vec![first.clone(), second.clone()]
            );
            accounts.update(cx, |accounts, cx| accounts.show(1, cx));
        });
        cx.run_until_parked();
        cx.update(|cx| {
            assert_eq!(accounts.read(cx).shown(cx), Some(second.clone()));
            assert!(!first.read(cx).shown && second.read(cx).shown);
            assert_eq!(cx.global::<AppHandle>().0, second);
        });
    }

    #[gpui_kit::test]
    fn a_call_in_one_account_makes_every_org_of_the_other_refuse_a_second(cx: &mut TestAppContext) {
        let (accounts, first, second) = two_accounts(cx);
        let org = guest(&second, cx);
        cx.update(|cx| second.update(cx, |state, cx| state.switch_org(&org, None, cx)));
        cx.run_until_parked();
        let _control = start_call(&first, cx);
        cx.update(|cx| {
            let states = accounts.read(cx).states(cx);
            assert_eq!(states.len(), 3);
            for state in states {
                assert_eq!(
                    state.read(cx).call_elsewhere,
                    state != first,
                    "{:?}",
                    state.read(cx).org()
                );
            }
            assert_eq!(super::call_holder(cx), Some(first.clone()));
            assert_eq!(super::call_or_shown(cx), Some(first.clone()));
        });
    }

    #[gpui_kit::test]
    fn taking_a_call_in_one_account_hangs_up_the_other(cx: &mut TestAppContext) {
        let (_accounts, first, second) = two_accounts(cx);
        let mut control = start_call(&first, cx);
        cx.update(|cx| {
            second.update(cx, |_, cx| {
                cx.emit(AppEvent::Org(OrgRequest::HangUpElsewhere))
            })
        });
        cx.run_until_parked();
        assert!(matches!(
            control.try_recv_command(),
            Some(CallCommand::Hangup)
        ));
    }

    #[gpui_kit::test]
    fn a_refused_guest_org_leaves_the_other_account_as_it_was(cx: &mut TestAppContext) {
        let (accounts, first, second) = two_accounts(cx);
        let (first_guest, second_guest) = (guest(&first, cx), guest(&second, cx));
        cx.update(|cx| first.update(cx, |state, cx| state.switch_org(&first_guest, None, cx)));
        cx.run_until_parked();
        cx.update(|cx| second.update(cx, |state, cx| state.switch_org(&second_guest, None, cx)));
        cx.run_until_parked();
        let second_shown = cx.update(|cx| {
            let shown = accounts.read(cx).shown(cx).unwrap();
            assert_eq!(shown.read(cx).org(), Some(&second_guest));
            assert_eq!(accounts.read(cx).states(cx).len(), 4);
            shown
        });
        cx.update(|cx| {
            let first_guest_state = accounts.read(cx).states(cx)[1].clone();
            first_guest_state.update(cx, |state, cx| {
                state.apply(
                    crate::backend::BackendEvent::GuestOrgRefused(first_guest.id.clone()),
                    cx,
                )
            });
        });
        cx.run_until_parked();
        cx.update(|cx| {
            assert_eq!(accounts.read(cx).shown(cx), Some(second_shown.clone()));
            assert!(second_shown.read(cx).shown && !first.read(cx).shown);
            assert_eq!(accounts.read(cx).states(cx).len(), 3);
            assert!(first.read(cx).org_needs_sign_in(&first_guest));
            assert!(!second.read(cx).org_needs_sign_in(&second_guest));
        });
    }
}
