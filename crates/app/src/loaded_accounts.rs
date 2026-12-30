//! The accounts loaded in the window, each with its orgs, and the one the window shows. What spans
//! accounts lives here: one call at a time, the call windows and call sounds of the org that holds
//! the call, and the chat another process asks for.

use gpui_kit::*;

use crate::app_state::{AppEvent, AppState};
use crate::loaded_orgs::{GuestSetup, LoadedOrgs, LoadedOrgsEvent};
use crate::views::shell::{AppShell, OpenTarget, Startup};

struct LoadedAccount {
    orgs: Entity<LoadedOrgs>,
    _subscription: Subscription,
}

/// At least one account, from [`install`] on.
pub struct LoadedAccounts {
    accounts: Vec<LoadedAccount>,
    shown: usize,
}

pub enum LoadedAccountsEvent {
    /// The window shows another org, or should open `open` in the one it shows.
    Shown { open: Option<OpenTarget> },
    /// A second process asked for this chat or channel; the window shows its org already.
    Open(OpenTarget),
    /// A guest org was stopped; its views go.
    Closed(Entity<AppState>),
}

impl EventEmitter<LoadedAccountsEvent> for LoadedAccounts {}

struct LoadedAccountsHandle(Entity<LoadedAccounts>);

impl Global for LoadedAccountsHandle {}

/// Loads the account the app starts with.
pub fn install(home: Entity<AppState>, setup: GuestSetup, cx: &mut App) -> Entity<LoadedAccounts> {
    let accounts = cx.new(|_| LoadedAccounts {
        accounts: Vec::new(),
        shown: 0,
    });
    cx.set_global(LoadedAccountsHandle(accounts.clone()));
    accounts.update(cx, |accounts, cx| accounts.add(home, setup, cx));
    accounts
}

fn handle(cx: &App) -> Option<Entity<LoadedAccounts>> {
    cx.try_global::<LoadedAccountsHandle>()
        .map(|handle| handle.0.clone())
}

/// Every loaded org of every account, each account's home org before its guest orgs.
pub fn states(cx: &App) -> Vec<Entity<AppState>> {
    handle(cx).map_or_else(Vec::new, |accounts| accounts.read(cx).states(cx))
}

/// The loaded org that holds the call, if one does.
pub fn call_holder(cx: &App) -> Option<Entity<AppState>> {
    states(cx)
        .into_iter()
        .find(|state| state.read(cx).call.is_some())
}

/// Whether any loaded org has a call, also one on hold or still connecting.
pub fn any_in_call(cx: &App) -> bool {
    states(cx).iter().any(|state| state.read(cx).in_call())
}

/// The org a quit or a sign-out asks about: the one that holds the call, else the shown one.
pub fn call_or_shown(cx: &App) -> Option<Entity<AppState>> {
    call_holder(cx).or_else(|| Some(handle(cx)?.read(cx).shown(cx)))
}

impl LoadedAccounts {
    /// Loads an account beside the others. The window shows the first one.
    fn add(&mut self, home: Entity<AppState>, setup: GuestSetup, cx: &mut Context<Self>) {
        let on_screen = self.accounts.is_empty();
        let orgs = cx.new(|cx| LoadedOrgs::new(home, setup, on_screen, cx));
        self.accounts.push(LoadedAccount {
            orgs: orgs.clone(),
            _subscription: cx.subscribe(&orgs, Self::on_orgs_event),
        });
        orgs.update(cx, |orgs, cx| orgs.show_start_org(cx));
    }

    pub fn shown(&self, cx: &App) -> Entity<AppState> {
        self.accounts[self.shown].orgs.read(cx).shown().clone()
    }

    fn states(&self, cx: &App) -> Vec<Entity<AppState>> {
        self.accounts
            .iter()
            .flat_map(|account| account.orgs.read(cx).states())
            .collect()
    }

    #[cfg(test)]
    pub fn orgs(&self) -> Vec<Entity<LoadedOrgs>> {
        self.accounts
            .iter()
            .map(|account| account.orgs.clone())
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
                let on_screen = self.accounts[self.shown].orgs == orgs;
                if !on_screen && *asked {
                    self.show(&orgs, cx);
                }
                if on_screen || *asked {
                    cx.emit(LoadedAccountsEvent::Shown { open: open.clone() });
                }
            }
            LoadedOrgsEvent::Open(target) => self.open(target, cx),
            LoadedOrgsEvent::Closed(state) => cx.emit(LoadedAccountsEvent::Closed(state.clone())),
            LoadedOrgsEvent::Call => self.follow_call(cx),
            LoadedOrgsEvent::HangUpElsewhere(taker) => {
                for other in self.states(cx).iter().filter(|other| *other != taker) {
                    other.update(cx, |state, cx| {
                        if state.call.is_some() {
                            state.leave_call(cx);
                        }
                    });
                }
            }
        }
    }

    /// The window goes to the account of `orgs`, in the org it showed last.
    fn show(&mut self, orgs: &Entity<LoadedOrgs>, cx: &mut Context<Self>) {
        let Some(index) = self
            .accounts
            .iter()
            .position(|account| account.orgs == *orgs)
            .filter(|index| *index != self.shown)
        else {
            return;
        };
        let previous = std::mem::replace(&mut self.shown, index);
        self.accounts[previous]
            .orgs
            .update(cx, |orgs, cx| orgs.set_on_screen(false, cx));
        orgs.update(cx, |orgs, cx| orgs.set_on_screen(true, cx));
        // With no call, call sounds and forwarded links go to the shown account.
        self.follow_call(cx);
        cx.notify();
    }

    /// A target no loaded org knows waits in the shown one.
    fn open(&mut self, target: &OpenTarget, cx: &mut Context<Self>) {
        let shown = self.accounts[self.shown].orgs.clone();
        let others = self.accounts.iter().map(|account| account.orgs.clone());
        let found = std::iter::once(shown)
            .chain(others)
            .find_map(|orgs| Some((orgs.clone(), orgs.read(cx).org_with(target, cx)?)));
        if let Some((orgs, state)) = found.filter(|(_, state)| *state != self.shown(cx)) {
            orgs.update(cx, |orgs, cx| orgs.switch_to(state, cx));
            self.show(&orgs, cx);
            cx.emit(LoadedAccountsEvent::Shown { open: None });
        }
        cx.emit(LoadedAccountsEvent::Open(target.clone()));
    }

    /// One call at a time across accounts and orgs: the others refuse a second one, and the call
    /// windows and call sounds follow the org that holds the call.
    fn follow_call(&mut self, cx: &mut Context<Self>) {
        let states = self.states(cx);
        let holder = states
            .iter()
            .find(|state| state.read(cx).call.is_some())
            .cloned();
        for state in &states {
            let elsewhere = holder.as_ref().is_some_and(|holder| holder != state);
            state.update(cx, |state, cx| {
                if std::mem::replace(&mut state.call_elsewhere, elsewhere) != elsewhere {
                    cx.emit(AppEvent::LiveMeeting);
                }
            });
        }
        let target =
            holder.unwrap_or_else(|| self.accounts[self.shown].orgs.read(cx).home().clone());
        for state in &states {
            state.read(cx).sync_call_presence();
        }
        if let Some(center) = crate::views::shell::notification_center(cx) {
            center.update(cx, |center, cx| center.follow_call(&target, cx));
        }
        if let Some(windows) = crate::views::shell::call_windows(cx) {
            windows.update(cx, |windows, _| windows.follow(&target));
        }
        // Deferred: it reads the loaded accounts, which are being updated here.
        #[cfg(target_os = "macos")]
        cx.defer(move |cx| crate::mac_terminate::note_calls(&target, cx));
    }
}

/// The main window's root: the shown org's views. Each org keeps its own views once shown, so
/// switching back finds its chat, scroll position and drafts as they were.
pub struct MainRoot {
    pub(crate) shells: Vec<(Entity<AppState>, Entity<AppShell>)>,
    pub(crate) shown: Entity<AppShell>,
    _subscription: Subscription,
    _focus_lost: Subscription,
}

impl MainRoot {
    pub fn new(
        open_target: Option<OpenTarget>,
        startup: Startup,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> MainRoot {
        let accounts = handle(cx).expect("loaded accounts are installed before the main window");
        let state = accounts.read(cx).shown(cx);
        let shell = cx.new(|cx| AppShell::new(state.clone(), open_target, startup, window, cx));
        accounts.update(cx, |accounts, cx| accounts.follow_call(cx));
        let root = MainRoot {
            shells: vec![(state, shell.clone())],
            shown: shell,
            _subscription: cx.subscribe_in(&accounts, window, Self::on_accounts_event),
            _focus_lost: cx.on_focus_lost(window, Self::refocus_shown_shell),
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
                let state = accounts.read(cx).shown(cx);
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
                self.drop_open_requests_behind(cx);
                cx.notify();
            }
            LoadedAccountsEvent::Open(target) => self
                .shown
                .update(cx, |shell, cx| shell.open_requested(target.clone(), cx)),
            LoadedAccountsEvent::Closed(state) => self.shells.retain(|(known, _)| known != state),
        }
    }

    /// A chat asked for in an org the user left must not open there unseen.
    fn drop_open_requests_behind(&self, cx: &mut Context<Self>) {
        for (_, shell) in self.shells.iter().filter(|(_, shell)| *shell != self.shown) {
            shell.update(cx, |shell, _| {
                shell.drop_open_request();
                shell.drop_message_to_open();
            });
        }
    }

    /// A focused element can vanish, like a call button when the call ends; shortcuts then
    /// still need the shell.
    fn refocus_shown_shell(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.shown
            .update(cx, |shell, cx| shell.restore_focus(window, cx));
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
mod tests;
