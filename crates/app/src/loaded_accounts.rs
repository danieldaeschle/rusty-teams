//! The accounts loaded in the window, each with its orgs, and the one the window shows. The rules
//! that span accounts live here: one call at a time, the call windows and call sounds following
//! the org that holds the call, and which org the app-wide parts point at.

use std::path::PathBuf;
use std::sync::Arc;
#[cfg(any(target_os = "linux", target_os = "macos"))]
use std::sync::Mutex;

use app_base::accounts::{Accounts, Slot};
use app_base::orgs::Org;
use app_base::user_activity::UserInput;
pub use app_widgets::loaded_accounts::slot_of;
use app_widgets::loaded_accounts::{
    AccountHooks, AccountModuleCounts, AccountOrgs, AccountRow, AccountSettings, OrgRow,
};
use gpui_kit::*;
use state::account_context::{AccountContext, TeamsContext};
use state::presence_link;
use state::sidebar_model::{channel_shown, channel_shows_unread, team_hoisted};

use crate::Arguments;
use crate::account_session::{self, AccountSession, SessionStop};
use crate::app_state::{AppHandle, AppState};
use crate::loaded_orgs::{LoadedOrgs, LoadedOrgsEvent};
use crate::views::shell::{AppShell, OpenTarget, Startup};

/// What quitting undoes for every loaded account, after the app loop ended.
#[derive(Clone, Default)]
pub struct OnExit {
    /// Every account's presence links, so quitting unregisters them all.
    pub presence: presence_link::Unregister,
    /// Each loaded account's sign-in browser, by the account it belongs to.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    browsers: Arc<Mutex<Vec<(Slot, crate::linux_browser::BrowserHost)>>>,
}

impl OnExit {
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    pub fn stop_browsers(&self) {
        let browsers = match self.browsers.lock() {
            Ok(browsers) => browsers.clone(),
            Err(_) => return,
        };
        for (_, browser) in browsers {
            browser.stop();
        }
    }

    /// The sign-in browsers of `slot`, which quitting no longer stops: the caller does.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    fn take_browsers(&self, slot: &Slot) -> Vec<crate::linux_browser::BrowserHost> {
        let Ok(mut browsers) = self.browsers.lock() else {
            return Vec::new();
        };
        let (taken, kept): (Vec<_>, Vec<_>) = std::mem::take(&mut *browsers)
            .into_iter()
            .partition(|(owner, _)| owner == slot);
        *browsers = kept;
        taken.into_iter().map(|(_, browser)| browser).collect()
    }
}

struct LoadedAccount {
    slot: Slot,
    orgs: Entity<LoadedOrgs>,
    /// Chats with new messages across the account's orgs, for the account menu.
    unread: usize,
    stop: SessionStop,
    /// The backend's events on their way to the home org.
    _events: Option<Task<()>>,
    _subscription: Subscription,
}

pub struct LoadedAccounts {
    accounts: Vec<LoadedAccount>,
    shown: usize,
    /// The account shown before the shown one: closing the shown account goes back to it.
    previous: Option<Slot>,
    /// The org the window shows: the shown account's shown org.
    window: Option<Entity<AppState>>,
    on_exit: OnExit,
    list: Accounts,
    /// Where the list is kept; `None` for a demo or a custom session, which keep none.
    list_path: Option<PathBuf>,
    opener: Option<Opener>,
    /// Where tests keep the accounts' data folders instead of the real ones.
    #[cfg(test)]
    data_root: Option<PathBuf>,
}

/// What opening another account while the app runs needs.
pub struct Opener {
    /// The start flags that apply to every account, see [`Arguments::for_another_account`].
    pub arguments: Arguments,
    pub user_input: Arc<UserInput>,
}

pub enum LoadedAccountsEvent {
    /// The window shows another org, or should open `open` in the one it shows.
    Shown { open: Option<OpenTarget> },
    /// A guest org, or an org of a closed account, was stopped; its views go.
    Closed(Entity<AppState>),
}

impl EventEmitter<LoadedAccountsEvent> for LoadedAccounts {}

struct LoadedAccountsHandle(Entity<LoadedAccounts>);

impl Global for LoadedAccountsHandle {}

pub fn install(on_exit: OnExit, cx: &mut App) -> Entity<LoadedAccounts> {
    let accounts = cx.new(|_| LoadedAccounts {
        accounts: Vec::new(),
        shown: 0,
        previous: None,
        window: None,
        on_exit,
        list: Accounts::default(),
        list_path: None,
        opener: None,
        #[cfg(test)]
        data_root: None,
    });
    cx.set_global(LoadedAccountsHandle(accounts.clone()));
    cx.set_global(AccountHooks {
        all_states,
        homes,
        rows,
        accounts_with_orgs,
        account_settings,
        module_counts,
        show_account,
        open_in_org,
        open_account,
        next_account_to_add,
        add_account,
        close_account,
        is_org_active,
        set_org_active,
        account_rail_saved,
        set_account_rail,
        account_tabs_saved,
        set_account_tabs,
        expanded_tabs_saved,
        set_expanded_tabs,
        observe: |changed, cx| {
            let accounts = handle(cx)?;
            Some(cx.observe(&accounts, move |_, cx| changed(cx)))
        },
    });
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

/// The loaded accounts in the order they were opened, for the account menu.
pub fn rows(cx: &App) -> Vec<AccountRow> {
    handle(cx).map_or_else(Vec::new, |accounts| accounts.read(cx).rows(cx))
}

/// Shows the loaded account of `slot` in the window, in the org it showed last. Deferred: a menu
/// click may run while the loaded accounts or a state they update are being updated. An account
/// that is no longer loaded is left alone.
pub fn show_account(slot: Slot, cx: &mut App) {
    let Some(accounts) = handle(cx) else {
        return;
    };
    cx.defer(move |cx| {
        accounts.update(cx, |accounts, cx| {
            if let Some(index) = accounts.index_of(&slot)
                && accounts.shown != index
            {
                accounts.show(index, cx);
            }
        })
    });
}

/// The loaded accounts with their orgs, in the account menu's order.
pub fn accounts_with_orgs(cx: &App) -> Vec<AccountOrgs> {
    handle(cx).map_or_else(Vec::new, |accounts| {
        accounts.read(cx).accounts_with_orgs(cx)
    })
}

/// Shows `org` of the loaded account of `slot` in the window, showing that account first when
/// another one is shown. Deferred like [`show_account`].
#[cfg(test)]
pub fn show_org(slot: Slot, org: Org, cx: &mut App) {
    open_in_org(slot, org, None, cx);
}

/// Shows `org` of the loaded account of `slot` like [`show_org`], and opens `conversation` there:
/// a notification may come from an account the window does not show. An org turned off is not
/// shown: only its account is. Deferred like
/// [`show_account`]: a toast click runs while the notification center is being updated.
pub fn open_in_org(slot: Slot, org: Org, conversation: Option<String>, cx: &mut App) {
    let Some(accounts) = handle(cx) else {
        return;
    };
    cx.defer(move |cx| {
        let loaded = accounts.read(cx);
        let Some((index, shown)) = loaded.index_of(&slot).map(|index| {
            let orgs = loaded.accounts[index].orgs.read(cx);
            (index, orgs.shown().clone())
        }) else {
            return;
        };
        // A toast from before the org was turned off: the account shows, never that org.
        let turned_off = org.guest && !loaded.list.is_org_active(&slot, &org.id);
        if turned_off || (conversation.is_none() && shown.read(cx).orgs.is_active(&org)) {
            accounts.update(cx, |accounts, cx| {
                if accounts.shown != index {
                    accounts.show(index, cx);
                }
            });
        } else {
            // Asked by the user: the account's orgs show it, which shows the account too.
            shown.update(cx, |state, cx| {
                state.switch_org(&org, conversation.as_deref(), cx)
            });
        }
    });
}

/// Whether the experimental account group shows in the rail, as saved for the whole app.
pub fn account_rail_saved(cx: &App) -> bool {
    handle(cx).is_some_and(|accounts| accounts.read(cx).list.account_rail)
}

/// Saves whether the account group shows in the rail. Deferred: a settings click may run while
/// the loaded accounts are being updated.
pub fn set_account_rail(on: bool, cx: &mut App) {
    let Some(accounts) = handle(cx) else {
        return;
    };
    cx.defer(move |cx| {
        accounts.update(cx, |accounts, cx| {
            if accounts.list.account_rail != on {
                accounts.list.account_rail = on;
                accounts.save_list();
                cx.notify();
            }
        })
    });
}

/// Whether the experimental account tab bar shows in the title bar, as saved for the whole app.
pub fn account_tabs_saved(cx: &App) -> bool {
    handle(cx).is_some_and(|accounts| accounts.read(cx).list.account_tabs)
}

/// Saves whether the title bar shows the account tab bar. Deferred like [`set_account_rail`].
pub fn set_account_tabs(on: bool, cx: &mut App) {
    let Some(accounts) = handle(cx) else {
        return;
    };
    cx.defer(move |cx| {
        accounts.update(cx, |accounts, cx| {
            if accounts.list.account_tabs != on {
                accounts.list.account_tabs = on;
                accounts.save_list();
                cx.notify();
            }
        })
    });
}

/// Whether the account tabs show expanded, as saved for the whole app.
pub fn expanded_tabs_saved(cx: &App) -> bool {
    handle(cx).is_some_and(|accounts| accounts.read(cx).list.expanded_tabs)
}

/// Saves whether the account tabs show expanded. Deferred like [`set_account_tabs`].
pub fn set_expanded_tabs(on: bool, cx: &mut App) {
    let Some(accounts) = handle(cx) else {
        return;
    };
    cx.defer(move |cx| {
        accounts.update(cx, |accounts, cx| {
            if accounts.list.expanded_tabs != on {
                accounts.list.expanded_tabs = on;
                accounts.save_list();
                cx.notify();
            }
        })
    });
}

/// Whether `org` of the account of `slot` is on in Settings > Accounts and orgs: an org that is
/// off sends no notifications and leaves the profile menu and the rail, as in Teams. The home
/// org stands for the account and is always on.
pub fn is_org_active(slot: &Slot, org: &Org, cx: &App) -> bool {
    !org.guest
        || handle(cx).is_none_or(|accounts| accounts.read(cx).list.is_org_active(slot, &org.id))
}

/// Turns `org` of the account of `slot` on or off, see [`is_org_active`]. An account that shows
/// the org turned off goes back to its home org. Deferred like [`set_account_rail`].
pub fn set_org_active(slot: Slot, org: Org, active: bool, cx: &mut App) {
    let Some(accounts) = handle(cx) else {
        return;
    };
    cx.defer(move |cx| {
        accounts.update(cx, |accounts, cx| {
            accounts.set_org_active(&slot, &org, active, cx)
        })
    });
}

/// The loaded accounts with all their orgs, the ones turned off too.
pub fn account_settings(cx: &App) -> Vec<AccountSettings> {
    handle(cx).map_or_else(Vec::new, |accounts| {
        let accounts = accounts.read(cx);
        accounts
            .rows(cx)
            .into_iter()
            .zip(&accounts.accounts)
            .map(|(row, loaded)| {
                let orgs = loaded.orgs.read(cx);
                let home = orgs.home().read(cx);
                let name = home
                    .directory
                    .me
                    .as_ref()
                    .map(|me| me.display_name.clone())
                    .filter(|name| !name.is_empty());
                let orgs_list = home
                    .orgs
                    .list
                    .iter()
                    .map(|org| {
                        let on = !org.guest || accounts.list.is_org_active(&row.slot, &org.id);
                        (org.clone(), on)
                    })
                    .collect();
                AccountSettings {
                    name,
                    shown: orgs.shown().clone(),
                    orgs: orgs_list,
                    row,
                }
            })
            .collect()
    })
}

/// Every loaded account's per-module unread, in the account menu's order. Derived on demand from
/// the state each module keeps: real-time, with nothing kept between calls. A module whose state
/// an account does not have counts 0, never a made-up number.
pub fn module_counts(cx: &App) -> Vec<(Slot, AccountModuleCounts)> {
    handle(cx).map_or_else(Vec::new, |accounts| accounts.read(cx).module_counts(cx))
}

/// `--account`: shows that account, after opening it when it is not loaded yet. Deferred: the
/// forwarded command is read while the notification center is being updated, and opening and
/// showing an account update the center.
pub fn open_account(name: &str, cx: &mut App) {
    if let Some(accounts) = handle(cx) {
        let slot = Some(name.to_owned());
        cx.defer(move |cx| accounts.update(cx, |accounts, cx| accounts.open_slot(slot, cx)));
    }
}

/// The account "Add another account" would open, `None` when it cannot add one: a demo with
/// every demo account loaded, or a session that keeps no account list (`--database`,
/// `--endpoint`), whose added account would be gone after the sign-in restart.
pub fn next_account_to_add(cx: &App) -> Option<Slot> {
    handle(cx)?.read(cx).next_slot()
}

/// "Add another account": opens a new account beside the others and shows it. A new real
/// account shows the email prompt (ADR 0031); a demo opens its next fictional account. Deferred
/// like [`show_account`].
pub fn add_account(cx: &mut App) {
    let Some(accounts) = handle(cx) else {
        return;
    };
    cx.defer(move |cx| {
        accounts.update(cx, |accounts, cx| {
            if let Some(slot) = accounts.next_slot() {
                accounts.open_slot(slot, cx);
            }
        })
    });
}

/// Closes the loaded account of `slot`, see [`LoadedAccounts::close_slot`]. Deferred: the email
/// prompt's Cancel runs while the views of that account are being updated.
pub fn close_account(slot: Slot, cx: &mut App) {
    let Some(accounts) = handle(cx) else {
        return;
    };
    cx.defer(move |cx| {
        accounts.update(cx, |accounts, cx| {
            accounts.close_slot(&slot, cx);
        })
    });
}

/// The loaded accounts other than `except` that are signed in, or about to sign in, as
/// `email`, with the kind of account each one is. An account still at the email prompt is
/// nobody yet.
pub fn accounts_with_email(email: &str, except: &Slot, cx: &App) -> Vec<(Slot, TeamsContext)> {
    let email = email.trim().to_lowercase();
    if email.is_empty() {
        return Vec::new();
    }
    let Some(accounts) = handle(cx) else {
        return Vec::new();
    };
    accounts
        .read(cx)
        .accounts
        .iter()
        .filter(|loaded| loaded.slot != *except)
        .filter_map(|loaded| {
            let home = loaded.orgs.read(cx).home().read(cx);
            let known = !home.mode.needs_email_prompt
                && emails_of(home)
                    .iter()
                    .any(|known| known.trim().to_lowercase() == email);
            known.then(|| (loaded.slot.clone(), home.mode.context))
        })
        .collect()
}

/// The addresses an account's home org is known by: the signed-in mail and sign-in name, else,
/// until the sign-in tells who it is, the email typed at its prompt. The browser may sign in
/// someone else than the typed address.
fn emails_of(home: &AppState) -> Vec<String> {
    let upn = home.store.meta("me_upn").ok().flatten();
    known_emails(&home.own_email, upn, || {
        let path = AccountContext::path(&home.account).filter(|_| !home.mode.demo)?;
        AccountContext::load(&path).typed_email().map(str::to_owned)
    })
}

fn known_emails(
    own_email: &str,
    upn: Option<String>,
    typed: impl FnOnce() -> Option<String>,
) -> Vec<String> {
    let signed_in: Vec<String> = std::iter::once(own_email.to_owned())
        .chain(upn)
        .filter(|email| !email.trim().is_empty())
        .collect();
    if signed_in.is_empty() {
        typed().into_iter().collect()
    } else {
        signed_in
    }
}

/// Whether accounts other than the one of `slot` are loaded.
pub fn others_loaded(slot: &Slot, cx: &App) -> bool {
    handle(cx).is_some_and(|accounts| {
        accounts
            .read(cx)
            .accounts
            .iter()
            .any(|loaded| loaded.slot != *slot)
    })
}

/// The account of `slot` leaves at the next start: the account list names another one to show
/// then. Not deferred: a sign-out quits right after.
pub fn show_another_at_next_start(slot: &Slot, cx: &mut App) {
    if let Some(accounts) = handle(cx) {
        accounts.update(cx, |accounts, _| accounts.hand_over_shown(slot));
    }
}

/// The account of `slot` signs out: whoever signs in to it next starts with every org on. Not
/// deferred: a sign-out quits right after.
pub fn forget_inactive_orgs(slot: &Slot, cx: &mut App) {
    if let Some(accounts) = handle(cx) {
        accounts.update(cx, |accounts, _| {
            let before = accounts.list.inactive_orgs.len();
            accounts
                .list
                .inactive_orgs
                .retain(|inactive| inactive.slot != *slot);
            if accounts.list.inactive_orgs.len() != before {
                accounts.save_list();
            }
        });
    }
}

/// The loaded org that holds the call, if one does.
pub fn call_holder(cx: &App) -> Option<Entity<AppState>> {
    all_states(cx)
        .into_iter()
        .find(|state| state.read(cx).call.is_some())
}

/// The org a quit asks about: the one that holds the call, else the shown one.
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
        let slot = app_base::accounts::slot_of(&session.account);
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        if let Some(browser) = session.browser()
            && let Ok(mut browsers) = self.on_exit.browsers.lock()
        {
            browsers.push((slot.clone(), browser));
        }
        let setup = session.guests();
        let stop = session.stopper();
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
            if let Some(name) = slot.as_deref() {
                home.update(cx, |state, _| crate::demo::name_account(state, name));
            }
        }
        let events = events.map(|events| events.forward(home.downgrade(), cx));
        let orgs = cx.new(|cx| LoadedOrgs::new(home.clone(), setup, cx));
        self.accounts.push(LoadedAccount {
            slot: slot.clone(),
            orgs: orgs.clone(),
            unread: 0,
            stop,
            _events: events,
            _subscription: cx.subscribe(&orgs, Self::on_orgs_event),
        });
        if first {
            self.window = Some(home.clone());
        } else if let Some(center) = crate::views::shell::notification_center(cx) {
            center.update(cx, |center, cx| center.watch_account(&home, cx));
        }
        // The mailbox settings it reads also set the date format, so it does not wait for its tab.
        app_calendar_state::calendar(&home, cx);
        crate::agent_api::watch(&home, cx);
        orgs.update(cx, |orgs, cx| orgs.show_start_org(cx));
        self.count_unread(&orgs, cx);
        self.follow_call(cx);
        home
    }

    /// See [`show_another_at_next_start`].
    fn hand_over_shown(&mut self, slot: &Slot) {
        if self.list.shown != *slot {
            return;
        }
        let other = self
            .previous
            .clone()
            .filter(|previous| previous != slot && self.index_of(previous).is_some())
            .or_else(|| {
                self.accounts
                    .iter()
                    .map(|loaded| loaded.slot.clone())
                    .find(|other| other != slot)
            });
        if let Some(other) = other {
            self.list.shown = other;
            self.save_list();
        }
    }

    /// Keeps `list` at `path` from now on, and opens the accounts added to it with `opener`.
    pub fn keep_list(&mut self, list: Accounts, path: Option<PathBuf>, opener: Opener) {
        self.list = list;
        self.list_path = path;
        self.opener = Some(opener);
    }

    /// Shows the account at `index`, in the org it showed last.
    pub fn show(&mut self, index: usize, cx: &mut Context<Self>) {
        if index >= self.accounts.len() {
            return;
        }
        // The list may have come after the accounts opened, at start.
        self.leave_inactive_orgs(cx);
        self.count_all_unread(cx);
        self.set_shown(index);
        self.show_window(None, cx);
    }

    /// Shows the account of `slot`, after opening it and adding it to the list when it is new.
    /// A new account's email prompt offers Cancel, which closes it again.
    pub fn open_slot(&mut self, slot: Slot, cx: &mut Context<Self>) {
        if let Some(index) = self.accounts.iter().position(|loaded| loaded.slot == slot) {
            self.show(index, cx);
            return;
        }
        let Some(opener) = &self.opener else {
            return;
        };
        let account = match app_base::accounts::account(&slot) {
            Ok(account) => account,
            Err(error) => {
                app_base::diagnostics::record(format!("open account: {error}"));
                return;
            }
        };
        let notice = account_session::prepare_folder(&account, &opener.arguments);
        // Asked for again: a finished sign-out from among several no longer takes it off the
        // list at the next start.
        if !opener.arguments.demo
            && let Some(folder) = self.data_folder(&account)
        {
            crate::sign_out::leaves_list_in(&folder);
        }
        let mut session =
            AccountSession::open(account, &opener.arguments, self.on_exit.presence.clone());
        session.start(&opener.arguments, &opener.user_input);
        if self.list.add(&slot) {
            self.save_list();
        }
        let home = self.open(session, |state| state.added_while_running = true, cx);
        if let Some(key) = notice {
            home.update(cx, |state, cx| {
                state.raise_notice(app_base::ui_locale::tr(key), None, cx)
            });
        }
        self.show(self.accounts.len() - 1, cx);
    }

    /// The account "Add another account" opens, see [`next_account_to_add`].
    fn next_slot(&self) -> Option<Slot> {
        let opener = self.opener.as_ref()?;
        let loaded: Vec<&Slot> = self.accounts.iter().map(|loaded| &loaded.slot).collect();
        if opener.arguments.demo {
            return crate::demo::addable_accounts()
                .map(|account| Some(account.name.to_owned()))
                .find(|slot| !loaded.contains(&slot));
        }
        self.list_path.as_ref()?;
        app_base::accounts::next_free_slot(
            self.list.slots.iter().chain(loaded),
            app_base::accounts::has_data_folder,
        )
    }

    /// Closes the loaded account of `slot`: shows the account shown before it first when it is
    /// the shown one, drops the views and notifications of its orgs, stops its backend and
    /// sign-in browser and takes it off the account list. Refused for the last account, an
    /// account not loaded and one in a call. Its data folder stays, so its name is not handed out
    /// again.
    pub fn close_slot(&mut self, slot: &Slot, cx: &mut Context<Self>) -> bool {
        self.close(slot, true, cx)
    }

    /// [`Self::close_slot`]; `delist` false keeps the account on the list.
    fn close(&mut self, slot: &Slot, delist: bool, cx: &mut Context<Self>) -> bool {
        let Some(index) = self.index_of(slot) else {
            return false;
        };
        if self.accounts.len() < 2 {
            return false;
        }
        let states = self.accounts[index].orgs.read(cx).states();
        if states.iter().any(|state| state.read(cx).call.is_some()) {
            return false;
        }
        if index == self.shown {
            let back = self
                .previous
                .as_ref()
                .and_then(|previous| self.index_of(previous))
                .filter(|back| *back != index)
                .unwrap_or(usize::from(index == 0));
            self.show(back, cx);
        }
        let closed = self.accounts.remove(index);
        // The guest orgs' syncs hold their presence links and the browser holds the tabs the
        // unregister takes its tokens from: both stop after it.
        let guests = closed.orgs.update(cx, |orgs, _| orgs.stop());
        closed.stop.after(move || drop(guests));
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        {
            let browsers = self.on_exit.take_browsers(slot);
            closed.stop.after(move || {
                for browser in browsers {
                    browser.stop();
                }
            });
        }
        closed.stop.stop();
        for state in &states {
            state.update(cx, |state, _| state.stop_personal_realtime());
        }
        drop(closed);
        if self.shown > index {
            self.shown -= 1;
        }
        if self.previous.as_ref() == Some(slot) {
            self.previous = None;
        }
        let center = crate::views::shell::notification_center(cx);
        for state in &states {
            if let Some(center) = &center {
                center.update(cx, |center, _| center.forget_org(state));
            }
            cx.emit(LoadedAccountsEvent::Closed(state.clone()));
            crate::views::shell::forget_org_parts(state, cx);
        }
        if delist && self.list.remove(slot) {
            self.save_list();
        }
        self.follow_call(cx);
        cx.notify();
        true
    }

    /// The same person on the same kind of account signed in to two loaded accounts: the later
    /// one closes, and the earlier one is shown. Deferred: its views go.
    fn close_duplicates(&mut self, orgs: &Entity<LoadedOrgs>, cx: &mut Context<Self>) {
        let Some(identity) = identity_of(orgs, cx) else {
            return;
        };
        let mut same = self
            .accounts
            .iter()
            .filter(|loaded| identity_of(&loaded.orgs, cx).as_ref() == Some(&identity))
            .map(|loaded| loaded.slot.clone());
        let Some(kept) = same.next() else {
            return;
        };
        let later: Vec<Slot> = same.collect();
        if later.is_empty() {
            return;
        }
        let accounts = cx.entity();
        cx.defer(move |cx| {
            accounts.update(cx, |accounts, cx| {
                for slot in &later {
                    accounts.close_duplicate(slot, &kept, cx);
                }
            })
        });
    }

    /// Closes the account of `slot`, which `kept` is signed in to already, and shows `kept`. Its
    /// session cannot be removed while this process holds it: the next start signs it out and
    /// takes it off the list. Left alone in a call; the next sign-in event tries again.
    fn close_duplicate(&mut self, slot: &Slot, kept: &Slot, cx: &mut Context<Self>) {
        let Some(index) = self.index_of(slot) else {
            return;
        };
        let keeps_folders = self
            .opener
            .as_ref()
            .is_some_and(|opener| !opener.arguments.demo && opener.arguments.database.is_none());
        let account = self.accounts[index]
            .orgs
            .read(cx)
            .home()
            .read(cx)
            .account
            .clone();
        let folder = keeps_folders.then(|| self.data_folder(&account)).flatten();
        if !self.close(slot, false, cx) {
            return;
        }
        let signs_out = folder.is_some_and(|folder| {
            crate::sign_out::sign_out_and_leave_in(&folder)
                .inspect_err(|error| {
                    app_base::diagnostics::record(format!(
                        "accounts: duplicate not signed out: {error}"
                    ))
                })
                .is_ok()
        });
        let Some(kept) = self.index_of(kept) else {
            return;
        };
        self.show(kept, cx);
        let notice = if signs_out {
            "account_duplicate.closed"
        } else {
            "account_duplicate.closed_not_signed_out"
        };
        let home = self.accounts[kept].orgs.read(cx).home().clone();
        home.update(cx, |state, cx| {
            state.raise_notice(app_base::ui_locale::tr(notice), None, cx)
        });
    }

    fn data_folder(&self, account: &store::account::Account) -> Option<PathBuf> {
        #[cfg(test)]
        if let Some(root) = &self.data_root {
            return Some(root.join(account.name().unwrap_or("default")));
        }
        account.data_local_dir()
    }

    fn set_shown(&mut self, index: usize) {
        let before = self
            .accounts
            .get(self.shown)
            .map(|loaded| loaded.slot.clone());
        self.shown = index;
        let Some(loaded) = self.accounts.get(index) else {
            return;
        };
        if before.as_ref() != Some(&loaded.slot) {
            self.previous = before;
        }
        if self.list.shown != loaded.slot {
            self.list.shown = loaded.slot.clone();
            self.save_list();
        }
    }

    /// See [`set_org_active`].
    fn set_org_active(&mut self, slot: &Slot, org: &Org, active: bool, cx: &mut Context<Self>) {
        // Teams saves this to the account, but where is not known: kept beside the account list
        // until then.
        if !org.guest || !self.list.set_org_active(slot, &org.id, active) {
            return;
        }
        self.save_list();
        self.leave_inactive_orgs(cx);
        self.count_all_unread(cx);
        // Deferred: the center reads the loaded accounts, which are being updated here.
        if !active && let Some(center) = crate::views::shell::notification_center(cx) {
            cx.defer(move |cx| center.update(cx, |center, cx| center.drop_turned_off(cx)));
        }
        cx.notify();
    }

    fn count_all_unread(&mut self, cx: &mut Context<Self>) {
        let all: Vec<_> = self
            .accounts
            .iter()
            .map(|loaded| loaded.orgs.clone())
            .collect();
        for orgs in all {
            self.count_unread(&orgs, cx);
        }
    }

    /// An account never shows an org that is turned off: it goes back to its home org, which a
    /// start may still name as the org shown last. An org in a call stays until the call ends.
    fn leave_inactive_orgs(&mut self, cx: &mut Context<Self>) {
        for loaded in &self.accounts {
            let shown = loaded.orgs.read(cx).shown().read(cx);
            let shown_org = shown.orgs.active_guest().cloned();
            let in_call = shown.call.is_some();
            if !in_call
                && shown_org.is_some_and(|org| !self.list.is_org_active(&loaded.slot, &org.id))
            {
                loaded.orgs.update(cx, |orgs, cx| orgs.show_home(cx));
            }
        }
    }

    fn save_list(&self) {
        if let Some(path) = &self.list_path
            && let Err(error) = self.list.save(path)
        {
            app_base::diagnostics::record(format!("accounts: not saved: {error}"));
        }
    }

    /// Chats with new messages across the orgs of the account at `index`.
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn unread(&self, index: usize) -> usize {
        self.accounts.get(index).map_or(0, |loaded| loaded.unread)
    }

    pub fn rows(&self, cx: &App) -> Vec<AccountRow> {
        self.accounts
            .iter()
            .enumerate()
            .map(|(index, loaded)| {
                let signed_in = account_label(loaded.orgs.read(cx).home().read(cx));
                AccountRow {
                    index,
                    slot: loaded.slot.clone(),
                    signed_in: signed_in.is_some(),
                    label: signed_in
                        .unwrap_or_else(|| app_base::ui_locale::tr("status_menu.not_signed_in")),
                    unread: loaded.unread,
                    shown: index == self.shown,
                }
            })
            .collect()
    }

    fn index_of(&self, slot: &Slot) -> Option<usize> {
        self.accounts.iter().position(|loaded| loaded.slot == *slot)
    }

    pub fn accounts_with_orgs(&self, cx: &App) -> Vec<AccountOrgs> {
        self.rows(cx)
            .into_iter()
            .zip(&self.accounts)
            .map(|(row, loaded)| {
                let orgs = loaded.orgs.read(cx);
                let (home, shown) = (orgs.home().read(cx), orgs.shown().read(cx));
                let home_id = home.org().map(|org| org.id.clone());
                let mut orgs: Vec<OrgRow> = home
                    .switchable_orgs()
                    .iter()
                    .filter(|org| !org.guest || self.list.is_org_active(&row.slot, &org.id))
                    .map(|org| {
                        let active = shown.orgs.is_active(org);
                        let unread = if Some(&org.id) == home_id.as_ref() {
                            crate::notify::unread_conversation_ids(&home.sidebar).len()
                        } else {
                            home.org_unread.get(&org.id).map_or(0, |chats| chats.len())
                        };
                        OrgRow {
                            org: org.clone(),
                            unread,
                            active,
                            sign_in: !active && home.org_sign_in.contains(&org.id),
                        }
                    })
                    .collect();
                // With the others turned off the home org is alone again, as with no guest orgs.
                if orgs.len() < 2 {
                    orgs.clear();
                }
                let me = home
                    .directory
                    .me
                    .as_ref()
                    .map(|me| (me.user_id.clone(), me.display_name.clone()));
                let home_org = home.org().map(|org| org.name.clone());
                AccountOrgs {
                    row,
                    me,
                    home_org,
                    orgs,
                }
            })
            .collect()
    }

    /// The per-module unread of every loaded account, derived from the state each module keeps.
    /// The home org stands for the account, as the account menu's unread does.
    pub fn module_counts(&self, cx: &App) -> Vec<(Slot, AccountModuleCounts)> {
        self.accounts
            .iter()
            .enumerate()
            .map(|(index, loaded)| {
                let home = loaded.orgs.read(cx).home().clone();
                let state = home.read(cx);
                let counts = AccountModuleCounts {
                    activity: crate::views::shell::activity_for(&home, cx)
                        .map_or(0, |activity| activity.read(cx).feed().unread_count()),
                    chat: loaded.unread,
                    teams: unread_channel_count(&state.sidebar),
                    calendar: state.meeting_toasts.entries().len(),
                    calls: usize::from(state.call.is_some()),
                    // Agents act on the first account only: another account's count is a real 0.
                    agents: (index == 0)
                        .then(|| crate::agent_api::unseen_proposal_count(cx))
                        .unwrap_or(0),
                };
                (loaded.slot.clone(), counts)
            })
            .collect()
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
                    self.set_shown(index);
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
            LoadedOrgsEvent::Call => {
                self.follow_call(cx);
                self.leave_inactive_orgs(cx);
            }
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
            LoadedOrgsEvent::Identity => self.close_duplicates(&orgs, cx),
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
        // With no call, call sounds and forwarded links and commands go to the shown account.
        self.follow_call(cx);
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
        for state in &states {
            state.read(cx).sync_call_presence();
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
        // Deferred: it reads the loaded accounts, which are being updated here.
        #[cfg(target_os = "macos")]
        cx.defer(move |cx| crate::mac_terminate::note_calls(&target, cx));
    }

    fn count_unread(&mut self, orgs: &Entity<LoadedOrgs>, cx: &mut Context<Self>) {
        let Some(slot) = self
            .accounts
            .iter()
            .find(|loaded| loaded.orgs == *orgs)
            .map(|loaded| loaded.slot.clone())
        else {
            return;
        };
        let home = orgs.read(cx).home().read(cx);
        let home_org = home.org().map(|org| org.id.clone());
        let unread = crate::notify::unread_conversation_ids(&home.sidebar).len()
            + home
                .org_unread
                .iter()
                .filter(|(org_id, _)| Some(*org_id) != home_org.as_ref())
                .filter(|(org_id, _)| self.list.is_org_active(&slot, org_id))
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

/// Who is signed in to the home org of `orgs`, on which kind of account. A work or school
/// account and a personal account are two accounts even with the same address; the demo
/// accounts share their person on purpose.
fn identity_of(orgs: &Entity<LoadedOrgs>, cx: &App) -> Option<(TeamsContext, String)> {
    let home = orgs.read(cx).home().read(cx);
    if home.mode.demo {
        return None;
    }
    let me = home.directory.me.as_ref()?;
    (!me.user_id.is_empty()).then(|| (home.mode.context, me.user_id.clone()))
}

/// How the account menu names an account: who is signed in to its home org, `None` while nobody
/// is. Never the account's folder name, which the user never chose.
fn account_label(home: &AppState) -> Option<String> {
    if !home.own_email.is_empty() {
        return Some(home.own_email.clone());
    }
    home.directory
        .me
        .as_ref()
        .map(|me| me.display_name.clone())
        .filter(|name| !name.is_empty())
}

/// Channels with new messages in a sidebar's teams, beyond the chats: the channel rows the Teams
/// list shows as unread, in the teams the list shows — the hidden ones only while they are
/// hoisted by a channel with personal @mentions.
fn unread_channel_count(sidebar: &store::Sidebar) -> usize {
    sidebar
        .teams
        .iter()
        .filter(|team| !team.hidden || team_hoisted(team))
        .map(|team| {
            team.channels
                .iter()
                .filter(|channel| channel_shown(team, &channel.id))
                .filter(|channel| channel_shows_unread(team, channel))
                .count()
        })
        .sum()
}

/// The main window's root: the shown org's views. Each org keeps its own views once shown, so
/// switching back finds its chat, scroll position and drafts as they were.
pub struct MainRoot {
    shells: Vec<(Entity<AppState>, Entity<AppShell>)>,
    shown: Entity<AppShell>,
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
                // A switch from the folded rail's flyout leaves it closed for the next visit. Open
                // settings follow: turning off the org the window shows switches from the dialog.
                if shell != self.shown {
                    let settings = self.shown.update(cx, |shown, cx| {
                        shown.close_rail_flyout(cx);
                        shown.take_settings(cx)
                    });
                    if let Some(section) = settings {
                        shell.update(cx, |shell, cx| shell.open_settings(section, window, cx));
                    }
                }
                self.shown = shell;
                cx.notify();
            }
            LoadedAccountsEvent::Closed(state) => self.shells.retain(|(known, _)| known != state),
        }
    }

    /// A focused element can vanish, like a call button when the call ends; shortcuts then
    /// still need the shell.
    fn refocus_shown_shell(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.shown
            .update(cx, |shell, cx| shell.restore_focus(window, cx));
    }

    /// The views the window shows.
    #[cfg(test)]
    pub(crate) fn shown_shell(&self) -> Entity<AppShell> {
        self.shown.clone()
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
mod feature_tests;

#[cfg(test)]
pub(crate) mod tests {
    use crate::call::{ActiveCall, CallModel};
    use app_base::orgs::Org;
    use calling::{CallCommand, CallControl, call_channel};
    use gpui_kit::{AppContext as _, Entity, TestAppContext};
    use store::account::Account;

    use app_base::accounts::{ACCOUNTS_FILE, Accounts};
    use app_base::user_activity::UserInput;

    use super::{LoadedAccounts, OnExit, Opener, install};
    use crate::Arguments;
    use crate::account_session::AccountSession;
    use crate::app_state::{AppEvent, AppHandle, AppState};
    use crate::call::remote_command::RemoteCommand;
    use crate::org_actions::OrgRequest;
    use crate::views::shell::Startup;

    pub(crate) fn open(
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

    /// The demo with several accounts, as `--demo --account multiple` loads them: the default
    /// one, a named mirror of it, and the demo's two extra accounts. Own names keep tests apart.
    pub(crate) fn demo_accounts(
        mirror: &str,
        cx: &mut TestAppContext,
    ) -> (Entity<LoadedAccounts>, Vec<Entity<AppState>>) {
        cx.update(gpui_kit::init);
        let accounts = cx.update(|cx| install(OnExit::default(), cx));
        let names = [format!("{mirror}-default"), mirror.to_owned()]
            .into_iter()
            .chain(
                crate::demo::EXTRA_ACCOUNTS
                    .iter()
                    .map(|account| account.name.to_owned()),
            );
        let homes = names.map(|name| open(&accounts, &name, cx)).collect();
        cx.run_until_parked();
        (accounts, homes)
    }

    pub(crate) const FIRST: &str = "loaded-accounts-first";
    pub(crate) const SECOND: &str = "loaded-accounts-second";

    pub(crate) fn slot(name: &str) -> app_base::accounts::Slot {
        Some(name.to_owned())
    }

    pub(crate) fn guest(home: &Entity<AppState>, cx: &mut TestAppContext) -> Org {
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

    pub(crate) fn start_call(state: &Entity<AppState>, cx: &mut TestAppContext) -> CallControl {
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

    /// Two demo accounts, [`FIRST`] shown and [`SECOND`] behind it.
    pub(crate) fn two_accounts(
        cx: &mut TestAppContext,
    ) -> (Entity<LoadedAccounts>, Entity<AppState>, Entity<AppState>) {
        cx.update(gpui_kit::init);
        let accounts = cx.update(|cx| install(OnExit::default(), cx));
        let first = open(&accounts, FIRST, cx);
        let second = open(&accounts, SECOND, cx);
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
    fn the_account_menu_lists_the_accounts_in_order_with_the_shown_one_and_their_unread(
        cx: &mut TestAppContext,
    ) {
        let (accounts, _first, second) = two_accounts(cx);
        cx.update(|cx| {
            let rows = super::rows(cx);
            let labels: Vec<_> = rows.iter().map(|row| row.label.clone()).collect();
            assert_eq!(
                labels,
                [
                    crate::demo::account_email("loaded-accounts-first"),
                    crate::demo::account_email("loaded-accounts-second"),
                ]
            );
            assert_eq!(
                rows.iter()
                    .map(|row| (row.index, row.shown))
                    .collect::<Vec<_>>(),
                [(0, true), (1, false)]
            );
            for row in &rows {
                assert_eq!(row.unread, accounts.read(cx).unread(row.index));
            }
            assert!(rows[1].unread > 0, "the demo has chats with new messages");
            second.update(cx, |state, _| state.own_email.clear());
            let me = second.read(cx).directory.me.clone().expect("the demo user");
            assert_eq!(super::rows(cx)[1].label, me.display_name);
        });
    }

    #[gpui_kit::test]
    fn the_rail_lists_each_account_with_its_orgs_in_menu_order_and_their_unread(
        cx: &mut TestAppContext,
    ) {
        let (loaded, first, _second) = two_accounts(cx);
        cx.update(|cx| {
            let homes = loaded.read(cx).homes(cx);
            let accounts = super::accounts_with_orgs(cx);
            assert_eq!(accounts.len(), 2);
            assert_eq!(
                accounts
                    .iter()
                    .map(|account| account.row.clone())
                    .collect::<Vec<_>>(),
                super::rows(cx)
            );
            for (account, home) in accounts.iter().zip(&homes) {
                let home = home.read(cx);
                let names: Vec<_> = account.orgs.iter().map(|row| row.org.clone()).collect();
                assert_eq!(names, home.switchable_orgs(), "the menu's org order");
                let me = home.directory.me.clone().expect("the demo user");
                assert_eq!(account.me, Some((me.user_id, me.display_name)));
                assert_eq!(account.home_org, home.org().map(|org| org.name.clone()));
                assert_eq!(
                    account.orgs[0].unread,
                    crate::notify::unread_conversation_ids(&home.sidebar).len()
                );
                assert!(account.orgs[0].active && !account.orgs[0].org.guest);
                assert!(account.orgs[1..].iter().all(|row| !row.active));
                assert_eq!(
                    account.orgs.iter().map(|row| row.unread).sum::<usize>(),
                    account.row.unread,
                    "the orgs add up to the account's count"
                );
                assert!(
                    account.orgs[1].unread > 0,
                    "the demo's guest org has a new chat"
                );
                assert!(
                    account.orgs[2].sign_in,
                    "the demo's other guest org asks to sign in"
                );
                assert!(!account.orgs[0].sign_in && !account.orgs[1].sign_in);
            }
            first.update(cx, |state, _| {
                let home = state.orgs.list[0].clone();
                state.orgs.replace_list(vec![home]);
            });
            assert!(super::accounts_with_orgs(cx)[0].orgs.is_empty());
        });
    }

    #[gpui_kit::test]
    fn the_demo_extra_accounts_have_their_own_person_and_orgs(cx: &mut TestAppContext) {
        let (_accounts, homes) = demo_accounts("loaded-accounts-demo", cx);
        cx.update(|cx| {
            let accounts = super::accounts_with_orgs(cx);
            let orgs: Vec<_> = homes
                .iter()
                .map(|home| home.read(cx).orgs.list.len())
                .collect();
            assert_eq!(orgs, [3, 3, 1, 2]);
            let people: Vec<_> = accounts
                .iter()
                .map(|account| account.me.clone().expect("a demo person").1)
                .collect();
            assert_eq!(people[0], people[1], "the named mirror is the same person");
            assert_eq!(&people[2..], ["Rowan Reyes", "Kai Morgan"]);
            let labels: std::collections::HashSet<_> =
                accounts.iter().map(|account| &account.row.label).collect();
            assert_eq!(labels.len(), 4, "every account has its own address");
            let home_orgs: Vec<_> = accounts
                .iter()
                .map(|account| account.home_org.clone().unwrap_or_default())
                .collect();
            assert_eq!(
                home_orgs,
                ["Contoso", "Contoso", "Woodgrove Bank", "Adatum"]
            );
            // Every account has chats with new messages, the guest org of the last one too.
            assert!(accounts.iter().all(|account| account.row.unread > 0));
            assert!(accounts[3].orgs[1].unread > 0);
            assert!(accounts[2].orgs.is_empty(), "one org needs no org icons");
        });
    }

    #[gpui_kit::test]
    fn module_counts_cover_every_loaded_account(cx: &mut TestAppContext) {
        let (accounts, homes) = demo_accounts("module-counts", cx);
        cx.update(|cx| {
            let counts = super::module_counts(cx);
            let rows = accounts.read(cx).rows(cx);
            assert_eq!(counts.len(), homes.len());
            for ((slot, count), row) in counts.iter().zip(&rows) {
                assert_eq!(slot, &row.slot);
                assert_eq!(count.chat, row.unread, "chat is the account menu's unread");
            }
            assert!(rows[0].shown, "the first account is shown");
            assert!(
                rows.iter().all(|row| row.unread > 0),
                "the demo has chats with new messages"
            );
            // Pinned to the demo data, so a derivation hardcoded to 0 would not pass.
            assert!(
                counts.iter().any(|(_, count)| count.teams > 0),
                "the demo has unread channels"
            );
            // Agents act on the first account only: every later account's count is a real 0.
            assert!(counts[1..].iter().all(|(_, count)| count.agents == 0));
        });
        let _control = start_call(&homes[0], cx);
        cx.update(|cx| {
            let counts = super::module_counts(cx);
            assert_eq!(counts[0].1.calls, 1, "the account holds the call");
            assert!(counts[1..].iter().all(|(_, count)| count.calls == 0));
        });
        // The count follows the call, like every derivation here: nothing is kept between calls.
        cx.update(|cx| {
            homes[0].update(cx, |state, cx| {
                state.call = None;
                cx.emit(AppEvent::Call);
            })
        });
        cx.run_until_parked();
        cx.update(|cx| {
            assert!(
                super::module_counts(cx)
                    .iter()
                    .all(|(_, count)| count.calls == 0)
            );
        });
    }

    #[gpui_kit::test]
    fn a_rail_click_shows_the_account_or_org_in_place(cx: &mut TestAppContext) {
        let (accounts, first, second) = two_accounts(cx);
        let (first_guest, second_guest) = (guest(&first, cx), guest(&second, cx));
        let shown = |cx: &mut TestAppContext| {
            cx.update(|cx| {
                let state = accounts.read(cx).shown(cx).expect("an account is shown");
                let index = super::rows(cx).iter().position(|row| row.shown);
                (index, state.read(cx).org().cloned())
            })
        };
        let home_org = cx.update(|cx| first.read(cx).org().cloned());

        // An org of the shown account.
        cx.update(|cx| super::show_org(slot(FIRST), first_guest.clone(), cx));
        cx.run_until_parked();
        assert_eq!(shown(cx), (Some(0), Some(first_guest.clone())));

        // An org of another account: that account is shown, in that org.
        cx.update(|cx| super::show_org(slot(SECOND), second_guest.clone(), cx));
        cx.run_until_parked();
        assert_eq!(shown(cx), (Some(1), Some(second_guest.clone())));
        cx.update(|cx| {
            let window = accounts.read(cx).shown(cx).unwrap();
            assert!(window.read(cx).shown && !first.read(cx).shown);
            assert_eq!(cx.global::<AppHandle>().0, window);
        });

        // An account: it comes back in the org it showed last.
        cx.update(|cx| super::show_account(slot(FIRST), cx));
        cx.run_until_parked();
        assert_eq!(shown(cx), (Some(0), Some(first_guest.clone())));

        // The org another account shows already: that account is shown.
        cx.update(|cx| super::show_org(slot(SECOND), second_guest.clone(), cx));
        cx.run_until_parked();
        assert_eq!(shown(cx), (Some(1), Some(second_guest.clone())));

        // An account that is not loaded (any more) changes nothing.
        cx.update(|cx| super::show_account(slot("loaded-accounts-gone"), cx));
        cx.update(|cx| super::show_org(slot("loaded-accounts-gone"), first_guest.clone(), cx));
        cx.run_until_parked();
        assert_eq!(shown(cx), (Some(1), Some(second_guest.clone())));

        // Back to the first account's home org.
        let home = home_org.clone().expect("the home org");
        cx.update(|cx| super::show_org(slot(FIRST), home, cx));
        cx.run_until_parked();
        assert_eq!(shown(cx), (Some(0), home_org));
        cx.update(|cx| assert_eq!(accounts.read(cx).shown(cx), Some(first.clone())));
    }

    /// The main window of `first`, the shown account, with the notification center its views make.
    fn main_window(first: &Entity<AppState>, cx: &mut TestAppContext) -> Entity<super::MainRoot> {
        let root = cx.update(|cx| {
            crate::theme::apply(cx);
            crate::views::shell::install_globals(first, UserInput::new(), cx);
            crate::agents::install(first.clone(), cx);
            gpui_kit::open_window(gpui_kit::WindowOptions::default(), cx, |window, cx| {
                cx.new(|cx| super::MainRoot::new(None, Startup::default(), window, cx))
            })
            .expect("open the main window")
            .1
        });
        cx.run_until_parked();
        root
    }

    fn shown_state(root: &Entity<super::MainRoot>, cx: &mut TestAppContext) -> Entity<AppState> {
        root.read_with(cx, |root, _| {
            root.shells
                .iter()
                .find(|(_, shell)| *shell == root.shown)
                .map(|(state, _)| state.clone())
                .expect("the shown views belong to a state")
        })
    }

    fn center(cx: &mut TestAppContext) -> Entity<crate::notify::NotificationCenter> {
        cx.update(|cx| crate::views::shell::notification_center(cx))
            .expect("the main window made the notification center")
    }

    #[gpui_kit::test]
    fn picking_another_account_shows_its_views_in_the_same_window(cx: &mut TestAppContext) {
        let (accounts, first, second) = two_accounts(cx);
        let root = main_window(&first, cx);
        let shown_state = |cx: &mut TestAppContext| shown_state(&root, cx);
        assert_eq!(shown_state(cx), first);

        cx.update(|cx| super::show_account(slot(SECOND), cx));
        cx.run_until_parked();
        assert_eq!(shown_state(cx), second);
        cx.update(|cx| {
            assert!(second.read(cx).shown && !first.read(cx).shown);
            assert_eq!(cx.global::<AppHandle>().0, second);
            assert!(super::rows(cx)[1].shown);
        });

        cx.update(|cx| super::show_account(slot(FIRST), cx));
        cx.run_until_parked();
        assert_eq!(shown_state(cx), first);
        let shells = root.read_with(cx, |root, _| root.shells.len());
        assert_eq!(shells, 2, "each account keeps its views");
        cx.update(|cx| assert_eq!(accounts.read(cx).shown(cx), Some(first.clone())));
    }

    #[gpui_kit::test]
    fn an_account_asked_for_while_running_opens_beside_the_others_and_is_shown(
        cx: &mut TestAppContext,
    ) {
        cx.update(gpui_kit::init);
        let accounts = cx.update(|cx| install(OnExit::default(), cx));
        let first = open(&accounts, "loaded-accounts-running", cx);
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join(ACCOUNTS_FILE);
        let (running, added) = (
            Some("loaded-accounts-running".to_owned()),
            Some("loaded-accounts-added".to_owned()),
        );
        let opener = Opener {
            arguments: Arguments {
                demo: true,
                ..Arguments::default()
            },
            user_input: UserInput::new(),
        };
        let list = Accounts {
            slots: vec![running.clone()],
            shown: running.clone(),
            ..Accounts::default()
        };
        cx.update(|cx| {
            accounts.update(cx, |accounts, _| {
                accounts.keep_list(list, Some(path.clone()), opener)
            })
        });
        cx.update(|cx| super::open_account("loaded-accounts-added", cx));
        cx.run_until_parked();
        cx.update(|cx| {
            assert_eq!(accounts.read(cx).homes(cx).len(), 2);
            let shown = accounts.read(cx).shown(cx).unwrap();
            assert_ne!(shown, first);
            assert!(shown.read(cx).shown && !first.read(cx).shown);
            assert_eq!(
                shown.read(cx).own_email,
                crate::demo::account_email("loaded-accounts-added")
            );
        });
        let saved = Accounts::load(&path).unwrap();
        assert_eq!(saved.slots, [running.clone(), added.clone()]);
        assert_eq!(saved.shown, added);

        cx.update(|cx| super::open_account("loaded-accounts-running", cx));
        cx.run_until_parked();
        cx.update(|cx| {
            assert_eq!(accounts.read(cx).homes(cx).len(), 2);
            assert_eq!(accounts.read(cx).shown(cx), Some(first.clone()));
        });
        assert_eq!(Accounts::load(&path).unwrap().shown, running);
    }

    #[gpui_kit::test]
    fn an_account_forwarded_by_a_second_start_opens_while_the_notification_center_runs(
        cx: &mut TestAppContext,
    ) {
        let (accounts, first, second) = two_accounts(cx);
        let opener = Opener {
            arguments: Arguments {
                demo: true,
                ..Arguments::default()
            },
            user_input: UserInput::new(),
        };
        cx.update(|cx| {
            accounts.update(cx, |accounts, _| {
                accounts.keep_list(Accounts::default(), None, opener)
            })
        });
        let root = main_window(&first, cx);
        let center = center(cx);
        let forward = |name: &str, cx: &mut TestAppContext| {
            let command = RemoteCommand::OpenAccount(name.to_owned()).encode();
            cx.update(|cx| {
                center.update(cx, |center, cx| {
                    center.run_remote_commands(vec![command], cx)
                })
            });
            cx.run_until_parked();
        };

        // A loaded account is shown.
        forward(SECOND, cx);
        assert_eq!(shown_state(&root, cx), second);
        cx.update(|cx| assert_eq!(cx.global::<AppHandle>().0, second));

        // A new account opens beside the others and is shown.
        forward("loaded-accounts-forwarded", cx);
        let added = shown_state(&root, cx);
        cx.update(|cx| {
            assert_eq!(accounts.read(cx).homes(cx).len(), 3);
            assert_eq!(accounts.read(cx).shown(cx), Some(added.clone()));
            assert_eq!(
                added.read(cx).own_email,
                crate::demo::account_email("loaded-accounts-forwarded")
            );
            assert!(added.read(cx).shown && !second.read(cx).shown);
        });
        // Opened while another account was shown: forwarded links go to the new one.
        center.read_with(cx, |center, _| assert_eq!(*center.calls(), added));
    }

    #[gpui_kit::test]
    fn an_account_opened_while_running_keeps_the_read_only_flag(cx: &mut TestAppContext) {
        let (accounts, first, _second) = two_accounts(cx);
        // What `main` keeps for the accounts after the first, from a `--read-only` start.
        let command_line = Arguments {
            demo: true,
            read_only: true,
            ..Arguments::default()
        };
        let opener = Opener {
            arguments: command_line.for_another_account(),
            user_input: UserInput::new(),
        };
        cx.update(|cx| {
            accounts.update(cx, |accounts, _| {
                accounts.keep_list(Accounts::default(), None, opener)
            })
        });
        let root = main_window(&first, cx);
        let center = center(cx);
        let command = RemoteCommand::OpenAccount("loaded-accounts-read-only".to_owned()).encode();
        cx.update(|cx| {
            center.update(cx, |center, cx| {
                center.run_remote_commands(vec![command], cx)
            })
        });
        cx.run_until_parked();
        let added = shown_state(&root, cx);
        cx.update(|cx| {
            assert_ne!(added, first);
            assert!(added.read(cx).mode.read_only);
        });
    }

    pub(crate) fn demo_opener() -> Opener {
        Opener {
            arguments: Arguments {
                demo: true,
                ..Arguments::default()
            },
            user_input: UserInput::new(),
        }
    }

    /// [`two_accounts`] with their list kept at a file in `folder`, both listed.
    pub(crate) fn two_listed_accounts(
        folder: &std::path::Path,
        cx: &mut TestAppContext,
    ) -> (
        Entity<LoadedAccounts>,
        Entity<AppState>,
        Entity<AppState>,
        std::path::PathBuf,
    ) {
        let (accounts, first, second) = two_accounts(cx);
        let path = folder.join(ACCOUNTS_FILE);
        let list = Accounts {
            slots: vec![slot(FIRST), slot(SECOND)],
            shown: slot(FIRST),
            ..Accounts::default()
        };
        cx.update(|cx| {
            accounts.update(cx, |accounts, _| {
                accounts.keep_list(list, Some(path.clone()), demo_opener())
            })
        });
        (accounts, first, second, path)
    }

    fn shown_slot(cx: &mut TestAppContext) -> app_base::accounts::Slot {
        cx.update(|cx| {
            super::rows(cx)
                .into_iter()
                .find(|row| row.shown)
                .map(|row| row.slot)
                .expect("an account is shown")
        })
    }

    #[gpui_kit::test]
    fn closing_the_shown_account_goes_back_to_the_one_shown_before(cx: &mut TestAppContext) {
        let folder = tempfile::tempdir().unwrap();
        let (accounts, first, _second, path) = two_listed_accounts(folder.path(), cx);
        let third = open(&accounts, "loaded-accounts-third", cx);
        let root = main_window(&first, cx);
        let center = center(cx);
        // First, then the third, then the second: closing the second goes back to the third.
        cx.update(|cx| super::show_account(slot("loaded-accounts-third"), cx));
        cx.run_until_parked();
        cx.update(|cx| super::show_account(slot(SECOND), cx));
        cx.run_until_parked();
        let second = cx.update(|cx| accounts.read(cx).shown(cx).unwrap());
        assert_eq!(shown_state(&root, cx), second);
        let second_states = cx.update(|cx| accounts.read(cx).accounts[1].orgs.read(cx).states());
        let shells = root.read_with(cx, |root, _| root.shells.len());

        cx.update(|cx| super::close_account(slot(SECOND), cx));
        cx.run_until_parked();
        assert_eq!(shown_slot(cx), slot("loaded-accounts-third"));
        assert_eq!(shown_state(&root, cx), third);
        cx.update(|cx| {
            assert_eq!(cx.global::<AppHandle>().0, third);
            assert!(third.read(cx).shown);
            assert_eq!(
                accounts.read(cx).homes(cx),
                vec![first.clone(), third.clone()]
            );
            let rows: Vec<_> = super::rows(cx).into_iter().map(|row| row.slot).collect();
            assert_eq!(rows, [slot(FIRST), slot("loaded-accounts-third")]);
            assert!(
                super::all_states(cx)
                    .iter()
                    .all(|state| !second_states.contains(state))
            );
        });
        let after = root.read_with(cx, |root, _| {
            assert!(
                root.shells
                    .iter()
                    .all(|(state, _)| !second_states.contains(state)),
                "the closed account's views go"
            );
            root.shells.len()
        });
        assert_eq!(after, shells - 1);
        // Call sounds and forwarded links follow the account shown now.
        center.read_with(cx, |center, _| assert_eq!(*center.calls(), third));
        let saved = Accounts::load(&path).unwrap();
        assert_eq!(
            saved.slots,
            [slot(FIRST)],
            "only listed accounts stay listed"
        );
        assert_eq!(saved.shown, slot("loaded-accounts-third"));
    }

    #[gpui_kit::test]
    fn closing_an_account_behind_the_shown_one_leaves_the_window_alone(cx: &mut TestAppContext) {
        let folder = tempfile::tempdir().unwrap();
        let (accounts, first, second, path) = two_listed_accounts(folder.path(), cx);
        let root = main_window(&first, cx);
        let closed = cx.update(|cx| {
            accounts.update(cx, |accounts, cx| accounts.close_slot(&slot(SECOND), cx))
        });
        assert!(closed);
        cx.run_until_parked();
        assert_eq!(shown_state(&root, cx), first);
        cx.update(|cx| {
            assert_eq!(accounts.read(cx).homes(cx), vec![first.clone()]);
            assert!(!super::all_states(cx).contains(&second));
            assert!(first.read(cx).shown);
        });
        let saved = Accounts::load(&path).unwrap();
        assert_eq!((saved.slots, saved.shown), (vec![slot(FIRST)], slot(FIRST)));

        // The last account stays, and so does an account not loaded.
        let refused = cx.update(|cx| {
            accounts.update(cx, |accounts, cx| {
                (
                    accounts.close_slot(&slot(FIRST), cx),
                    accounts.close_slot(&slot("loaded-accounts-gone"), cx),
                )
            })
        });
        assert_eq!(refused, (false, false));
        cx.update(|cx| assert_eq!(accounts.read(cx).homes(cx), vec![first.clone()]));
        assert_eq!(Accounts::load(&path).unwrap().slots, [slot(FIRST)]);
    }

    #[test]
    fn the_typed_email_counts_only_until_the_sign_in_tells_who_it_is() {
        let typed = || Some("megan@contoso.example".to_owned());
        assert_eq!(
            super::known_emails("", None, typed),
            ["megan@contoso.example"]
        );
        assert_eq!(
            super::known_emails("adele@contoso.example", None, typed),
            ["adele@contoso.example"]
        );
        assert_eq!(
            super::known_emails("", Some("adele@contoso.example".to_owned()), typed),
            ["adele@contoso.example"]
        );
        assert!(super::known_emails(" ", Some(String::new()), || None).is_empty());
    }

    #[gpui_kit::test]
    fn closing_an_account_stops_its_session_and_guest_orgs(cx: &mut TestAppContext) {
        let folder = tempfile::tempdir().unwrap();
        let (accounts, _first, second, _path) = two_listed_accounts(folder.path(), cx);
        let (stop, orgs) = cx.update(|cx| {
            let loaded = &accounts.read(cx).accounts[1];
            (loaded.stop.clone(), loaded.orgs.clone())
        });
        let (realtime_ended, ended) = std::sync::mpsc::channel::<()>();
        cx.update(|cx| {
            second.update(cx, |state, cx| {
                state.run_personal_realtime(cx.spawn(async move |_, _| {
                    let _ended = realtime_ended;
                    std::future::pending::<()>().await
                }))
            })
        });
        assert!(!stop.is_stopped());
        cx.update(|cx| super::close_account(slot(SECOND), cx));
        cx.run_until_parked();
        assert!(stop.is_stopped());
        cx.update(|cx| assert!(orgs.read(cx).stopped()));
        assert_eq!(
            ended.recv_timeout(std::time::Duration::from_secs(5)),
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected),
            "the personal realtime client ends"
        );
    }

    #[gpui_kit::test]
    fn a_closed_account_unregisters_its_guest_orgs_presence_before_their_sync_stops(
        cx: &mut TestAppContext,
    ) {
        let folder = tempfile::tempdir().unwrap();
        let (accounts, _first, second, _path) = two_listed_accounts(folder.path(), cx);
        let org = guest(&second, cx);
        cx.update(|cx| second.update(cx, |state, cx| state.switch_org(&org, None, cx)));
        cx.run_until_parked();
        let (stop, orgs) = cx.update(|cx| {
            let loaded = &accounts.read(cx).accounts[1];
            (loaded.stop.clone(), loaded.orgs.clone())
        });
        // The guest org's sync holds its presence link, as the real one does.
        let mut unregisters = stop.presence().add_link();
        let (unregistered, answered) = std::sync::mpsc::channel();
        let runtime = app_base::runtime::handle();
        let sync = runtime.spawn(async move {
            if let Some(done) = unregisters.recv().await {
                let _ = unregistered.send(());
                let _ = done.send(());
            }
            std::future::pending::<()>().await
        });
        cx.update(|cx| {
            orgs.update(cx, |orgs, _| {
                assert_eq!(orgs.states().len(), 2, "the guest org is open");
                orgs.run_guests(sync.abort_handle())
            })
        });
        cx.update(|cx| super::close_account(slot(SECOND), cx));
        cx.run_until_parked();
        let timeout = std::time::Duration::from_secs(5);
        assert_eq!(answered.recv_timeout(timeout), Ok(()));
        assert!(runtime.block_on(sync).unwrap_err().is_cancelled());
    }

    /// Takes the two homes out of the demo, whose accounts share their person on purpose, and
    /// signs both in as the same person.
    fn sign_in_as_one_person(
        first: &Entity<AppState>,
        second: &Entity<AppState>,
        cx: &mut TestAppContext,
    ) {
        cx.update(|cx| {
            for home in [first, second] {
                home.update(cx, |state, _| {
                    state.mode.demo = false;
                    if let Some(me) = &mut state.directory.me {
                        me.user_id = "contoso-user-0001".to_owned();
                    }
                });
            }
        });
    }

    fn learn_who_signed_in(home: &Entity<AppState>, cx: &mut TestAppContext) {
        cx.update(|cx| home.update(cx, |_, cx| cx.emit(AppEvent::Directory)));
        cx.run_until_parked();
    }

    #[gpui_kit::test]
    fn the_same_person_signed_in_twice_closes_the_later_account_and_shows_the_first(
        cx: &mut TestAppContext,
    ) {
        let folder = tempfile::tempdir().unwrap();
        let (accounts, first, second, path) = two_listed_accounts(folder.path(), cx);
        cx.update(|cx| super::show_account(slot(SECOND), cx));
        cx.run_until_parked();
        sign_in_as_one_person(&first, &second, cx);
        learn_who_signed_in(&second, cx);
        cx.update(|cx| {
            assert_eq!(accounts.read(cx).homes(cx), vec![first.clone()]);
            assert_eq!(accounts.read(cx).shown(cx), Some(first.clone()));
            let notice = first
                .read(cx)
                .notice
                .as_ref()
                .map(|notice| notice.text.clone());
            assert_eq!(
                notice,
                Some(app_base::ui_locale::tr(
                    "account_duplicate.closed_not_signed_out"
                ))
            );
        });
        // Listed until the next start has signed it out.
        assert_eq!(
            Accounts::load(&path).unwrap().slots,
            [slot(FIRST), slot(SECOND)]
        );
    }

    #[gpui_kit::test]
    fn a_closed_duplicate_of_a_real_account_is_marked_for_sign_out(cx: &mut TestAppContext) {
        let folder = tempfile::tempdir().unwrap();
        let data = tempfile::tempdir().unwrap();
        let (accounts, first, second, _path) = two_listed_accounts(folder.path(), cx);
        cx.update(|cx| {
            accounts.update(cx, |accounts, _| {
                accounts.opener = Some(super::Opener {
                    arguments: Arguments::default(),
                    user_input: UserInput::new(),
                });
                accounts.data_root = Some(data.path().to_owned());
            })
        });
        sign_in_as_one_person(&first, &second, cx);
        learn_who_signed_in(&second, cx);
        let second_folder = data.path().join(SECOND);
        assert!(second_folder.join("sign-out-pending").exists());
        assert!(second_folder.join("sign-out-leaves-list").exists());
        assert!(!data.path().join(FIRST).exists());
        cx.update(|cx| {
            let notice = first
                .read(cx)
                .notice
                .as_ref()
                .map(|notice| notice.text.clone());
            assert_eq!(
                notice,
                Some(app_base::ui_locale::tr("account_duplicate.closed"))
            );
        });
    }

    #[gpui_kit::test]
    fn a_work_and_a_personal_account_of_one_person_both_stay(cx: &mut TestAppContext) {
        let (accounts, first, second) = two_accounts(cx);
        sign_in_as_one_person(&first, &second, cx);
        cx.update(|cx| {
            second.update(cx, |state, _| {
                state.mode.context = state::account_context::TeamsContext::Personal
            })
        });
        learn_who_signed_in(&second, cx);
        learn_who_signed_in(&first, cx);
        cx.update(|cx| {
            assert_eq!(
                accounts.read(cx).homes(cx),
                vec![first.clone(), second.clone()]
            )
        });
    }

    #[gpui_kit::test]
    fn the_demo_accounts_share_their_person_and_stay(cx: &mut TestAppContext) {
        let (accounts, first, second) = two_accounts(cx);
        learn_who_signed_in(&second, cx);
        cx.update(|cx| {
            assert_eq!(
                accounts.read(cx).homes(cx),
                vec![first.clone(), second.clone()]
            )
        });
    }

    #[gpui_kit::test]
    fn an_account_nobody_signed_in_to_is_never_named_by_its_folder_and_can_be_removed(
        cx: &mut TestAppContext,
    ) {
        let folder = tempfile::tempdir().unwrap();
        let (accounts, first, second, path) = two_listed_accounts(folder.path(), cx);
        cx.update(|cx| {
            second.update(cx, |state, _| {
                state.own_email.clear();
                state.directory.me = None;
            })
        });
        let rows = cx.update(|cx| super::rows(cx));
        assert!(rows[0].signed_in);
        assert!(!rows[1].signed_in);
        assert_eq!(
            rows[1].label,
            app_base::ui_locale::tr("status_menu.not_signed_in")
        );
        assert!(!rows[1].label.contains(SECOND));
        cx.update(|cx| {
            assert_eq!(super::accounts_with_orgs(cx)[1].row, rows[1]);
            assert_eq!(super::account_settings(cx)[1].row, rows[1]);
        });

        cx.update(|cx| super::close_account(slot(SECOND), cx));
        cx.run_until_parked();
        cx.update(|cx| assert_eq!(accounts.read(cx).homes(cx), vec![first.clone()]));
        assert_eq!(Accounts::load(&path).unwrap().slots, [slot(FIRST)]);
    }

    #[gpui_kit::test]
    fn an_account_in_a_call_is_not_closed(cx: &mut TestAppContext) {
        let (accounts, first, second) = two_accounts(cx);
        let _control = start_call(&second, cx);
        let closed = cx.update(|cx| {
            accounts.update(cx, |accounts, cx| accounts.close_slot(&slot(SECOND), cx))
        });
        assert!(!closed);
        cx.update(|cx| {
            assert_eq!(
                accounts.read(cx).homes(cx),
                vec![first.clone(), second.clone()]
            )
        });
    }

    #[gpui_kit::test]
    fn adding_an_account_in_the_demo_opens_the_next_fictional_one_in_place(
        cx: &mut TestAppContext,
    ) {
        let (accounts, homes) = demo_accounts("loaded-accounts-add", cx);
        let root = main_window(&homes[0], cx);
        // Without an opener nothing can be added.
        cx.update(|cx| assert_eq!(super::next_account_to_add(cx), None));
        cx.update(|cx| {
            accounts.update(cx, |accounts, _| {
                accounts.keep_list(Accounts::default(), None, demo_opener())
            })
        });
        let added = &crate::demo::ADDED_ACCOUNTS[0];
        cx.update(|cx| assert_eq!(super::next_account_to_add(cx), Some(slot(added.name))));

        cx.update(super::add_account);
        cx.run_until_parked();
        let shown = shown_state(&root, cx);
        cx.update(|cx| {
            assert_eq!(accounts.read(cx).homes(cx).len(), 5);
            assert_eq!(accounts.read(cx).shown(cx), Some(shown.clone()));
            assert_eq!(cx.global::<AppHandle>().0, shown);
            let state = shown.read(cx);
            assert_eq!(state.own_email, added.email);
            assert!(
                !state.mode.needs_email_prompt,
                "a demo account signs in at once"
            );
            let rows = super::rows(cx);
            assert_eq!(
                rows.last().map(|row| row.slot.clone()),
                Some(slot(added.name))
            );
            assert!(rows.last().unwrap().shown);
            let rail = super::accounts_with_orgs(cx);
            let last = rail.last().unwrap();
            assert_eq!(
                last.me.as_ref().map(|me| me.1.as_str()),
                Some(added.user_name)
            );
            assert_eq!(last.home_org.as_deref(), Some("Fourth Coffee"));
            let orgs: Vec<_> = last.orgs.iter().map(|row| row.org.name.as_str()).collect();
            assert_eq!(orgs, ["Fourth Coffee", "Proseware"]);
            // Every demo account is loaded now: the menu offers no more.
            assert_eq!(super::next_account_to_add(cx), None);
        });
        cx.update(super::add_account);
        cx.run_until_parked();
        cx.update(|cx| assert_eq!(accounts.read(cx).homes(cx).len(), 5));
    }

    #[gpui_kit::test]
    fn a_plain_demo_adds_the_demo_accounts_in_order_and_flags_them_as_added(
        cx: &mut TestAppContext,
    ) {
        cx.update(gpui_kit::init);
        let accounts = cx.update(|cx| install(OnExit::default(), cx));
        let first = open(&accounts, "loaded-accounts-plain", cx);
        cx.update(|cx| {
            accounts.update(cx, |accounts, _| {
                accounts.keep_list(Accounts::default(), None, demo_opener())
            })
        });
        let mut added = Vec::new();
        while let Some(next) = cx.update(|cx| super::next_account_to_add(cx)) {
            added.push(next);
            cx.update(super::add_account);
            cx.run_until_parked();
        }
        let expected: Vec<_> = crate::demo::addable_accounts()
            .map(|account| slot(account.name))
            .collect();
        assert_eq!(added, expected);
        cx.update(|cx| {
            let homes = accounts.read(cx).homes(cx);
            assert_eq!(homes.len(), 1 + expected.len());
            assert!(!first.read(cx).added_while_running, "opened at start");
            assert!(
                homes[1..]
                    .iter()
                    .all(|home| home.read(cx).added_while_running)
            );
        });
    }

    #[gpui_kit::test]
    fn outside_the_demo_an_added_account_is_a_free_account_folder_of_a_kept_list(
        cx: &mut TestAppContext,
    ) {
        let (accounts, _first, _second) = two_accounts(cx);
        let folder = tempfile::tempdir().unwrap();
        let opener = || Opener {
            arguments: Arguments::default(),
            user_input: UserInput::new(),
        };
        let list = Accounts {
            slots: vec![None, slot("account-2")],
            shown: None,
            ..Accounts::default()
        };
        let path = folder.path().join(ACCOUNTS_FILE);
        cx.update(|cx| {
            accounts.update(cx, |accounts, _| {
                accounts.keep_list(list.clone(), Some(path), opener())
            })
        });
        let next = cx
            .update(|cx| super::next_account_to_add(cx))
            .expect("a free account name");
        let name = next.as_deref().unwrap();
        let number: usize = name.strip_prefix("account-").unwrap().parse().unwrap();
        assert!(number >= 3, "{name}: account-2 is listed");
        // `--database` or `--endpoint` keep no list: the account would not outlive the restart.
        cx.update(|cx| accounts.update(cx, |accounts, _| accounts.keep_list(list, None, opener())));
        cx.update(|cx| assert_eq!(super::next_account_to_add(cx), None));
    }

    #[gpui_kit::test]
    fn forwarded_links_and_call_sounds_follow_the_shown_account_when_no_call_runs(
        cx: &mut TestAppContext,
    ) {
        let (_accounts, first, second) = two_accounts(cx);
        let _root = main_window(&first, cx);
        let center = center(cx);
        let calls =
            |cx: &mut TestAppContext| center.read_with(cx, |center, _| center.calls().clone());
        assert_eq!(calls(cx), first);

        cx.update(|cx| super::show_account(slot(SECOND), cx));
        cx.run_until_parked();
        assert_eq!(calls(cx), second);

        // A forwarded link runs on the shown account: not a Teams link, so it raises a notice.
        let notices = |cx: &mut TestAppContext| {
            cx.update(|cx| (first.read(cx).notice_count, second.read(cx).notice_count))
        };
        let before = notices(cx);
        let command = RemoteCommand::OpenLink("not-a-teams-link".to_owned()).encode();
        cx.update(|cx| {
            center.update(cx, |center, cx| {
                center.run_remote_commands(vec![command], cx)
            })
        });
        cx.run_until_parked();
        assert_eq!(notices(cx), (before.0, before.1 + 1));

        // And back: the first account gets them again.
        cx.update(|cx| super::show_account(slot(FIRST), cx));
        cx.run_until_parked();
        assert_eq!(calls(cx), first);
    }

    #[gpui_kit::test]
    fn a_message_toast_of_another_account_opens_its_chat_in_that_account(cx: &mut TestAppContext) {
        let (accounts, first, second) = two_accounts(cx);
        let root = main_window(&first, cx);
        let center = center(cx);
        let chat = cx.update(|cx| second.read(cx).sidebar.chats[0].id.clone());
        let toast = cx.update(|cx| {
            center.update(cx, |center, cx| {
                center.present_message_from(&second, &chat, cx)
            })
        });
        cx.run_until_parked();
        cx.update(|cx| center.update(cx, |center, cx| center.activate(toast, cx)));
        cx.run_until_parked();
        assert_eq!(shown_state(&root, cx), second);
        cx.update(|cx| {
            assert_eq!(accounts.read(cx).shown(cx), Some(second.clone()));
            assert!(second.read(cx).shown && !first.read(cx).shown);
            assert!(super::rows(cx)[1].shown);
            let selected = second
                .read(cx)
                .selection
                .as_ref()
                .map(|selection| selection.conversation_id().to_owned());
            assert_eq!(selected, Some(chat.clone()), "the toast's chat is open");
        });
    }

    #[gpui_kit::test]
    fn a_toast_that_came_while_its_account_was_shown_opens_there_after_a_switch(
        cx: &mut TestAppContext,
    ) {
        let (accounts, first, second) = two_accounts(cx);
        let root = main_window(&first, cx);
        let center = center(cx);
        // Not a chat either account has open: showing that chat withdraws its toast.
        let chat = cx.update(|cx| {
            let open: Vec<_> = [&first, &second]
                .iter()
                .filter_map(|state| state.read(cx).selection.clone())
                .map(|selection| selection.conversation_id().to_owned())
                .collect();
            first
                .read(cx)
                .sidebar
                .chats
                .iter()
                .map(|chat| chat.id.clone())
                .find(|id| !open.contains(id))
                .expect("the demo has a chat that is not open")
        });
        let toast = cx.update(|cx| {
            center.update(cx, |center, cx| {
                center.present_message_from(&first, &chat, cx)
            })
        });
        cx.update(|cx| super::show_account(slot(SECOND), cx));
        cx.run_until_parked();
        assert_eq!(shown_state(&root, cx), second);
        cx.update(|cx| center.update(cx, |center, cx| center.activate(toast, cx)));
        cx.run_until_parked();
        assert_eq!(shown_state(&root, cx), first);
        cx.update(|cx| {
            assert_eq!(accounts.read(cx).shown(cx), Some(first.clone()));
            let selected = first
                .read(cx)
                .selection
                .as_ref()
                .map(|selection| selection.conversation_id().to_owned());
            assert_eq!(selected, Some(chat.clone()), "the toast's chat is open");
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

    #[gpui_kit::test]
    fn an_org_turned_off_leaves_the_rail_rows_and_the_count_and_is_saved_for_its_account(
        cx: &mut TestAppContext,
    ) {
        let folder = tempfile::tempdir().unwrap();
        let (_accounts, first, second, path) = two_listed_accounts(folder.path(), cx);
        let (first_guest, second_guest) = (guest(&first, cx), guest(&second, cx));
        cx.update(|cx| {
            first.update(cx, |state, _| {
                state
                    .org_unread
                    .insert(first_guest.id.clone(), ["chat-a".to_owned()].into());
            })
        });
        let listed = |cx: &mut TestAppContext| {
            cx.update(|cx| {
                super::accounts_with_orgs(cx)[0]
                    .orgs
                    .iter()
                    .map(|row| row.org.id.clone())
                    .collect::<Vec<_>>()
            })
        };
        let before = listed(cx);
        assert!(before.contains(&first_guest.id));
        cx.update(|cx| {
            first.update(cx, |_, cx| cx.emit(AppEvent::Status));
        });
        cx.run_until_parked();
        let unread_before = cx.update(|cx| super::rows(cx)[0].unread);
        let guest_unread = cx.update(|cx| first.read(cx).org_unread[&first_guest.id].len());
        assert!(guest_unread > 0);

        cx.update(|cx| super::set_org_active(slot(FIRST), first_guest.clone(), false, cx));
        cx.run_until_parked();
        let after = listed(cx);
        assert!(!after.contains(&first_guest.id));
        assert_eq!(after.len(), before.len() - 1);
        assert_eq!(
            cx.update(|cx| super::rows(cx)[0].unread),
            unread_before - guest_unread,
            "its chats no longer count"
        );
        cx.update(|cx| {
            assert!(!super::is_org_active(&slot(FIRST), &first_guest, cx));
            assert!(
                super::is_org_active(&slot(SECOND), &second_guest, cx),
                "the other account keeps its orgs"
            );
            let settings = super::account_settings(cx);
            assert!(settings[0].orgs.contains(&(first_guest.clone(), false)));
        });
        let saved = Accounts::load(&path).unwrap();
        assert!(!saved.is_org_active(&slot(FIRST), &first_guest.id));
        assert!(saved.is_org_active(&slot(SECOND), &first_guest.id));

        cx.update(|cx| super::set_org_active(slot(FIRST), first_guest.clone(), true, cx));
        cx.run_until_parked();
        assert_eq!(listed(cx), before);
        assert!(Accounts::load(&path).unwrap().inactive_orgs.is_empty());
    }

    #[gpui_kit::test]
    fn the_home_org_stays_on(cx: &mut TestAppContext) {
        let folder = tempfile::tempdir().unwrap();
        let (_accounts, first, _second, path) = two_listed_accounts(folder.path(), cx);
        let home = cx.update(|cx| first.read(cx).org().cloned().expect("the home org"));
        cx.update(|cx| super::set_org_active(slot(FIRST), home.clone(), false, cx));
        cx.run_until_parked();
        cx.update(|cx| assert!(super::is_org_active(&slot(FIRST), &home, cx)));
        assert!(Accounts::load(&path).is_none_or(|saved| saved.inactive_orgs.is_empty()));
    }

    #[gpui_kit::test]
    fn turning_off_the_org_an_account_shows_goes_back_to_its_home_org(cx: &mut TestAppContext) {
        let (accounts, first, second) = two_accounts(cx);
        let (first_guest, second_guest) = (guest(&first, cx), guest(&second, cx));
        let shown_org = |slot_name: &str, cx: &mut TestAppContext| {
            cx.update(|cx| {
                let loaded = accounts.read(cx);
                let index = loaded.index_of(&slot(slot_name)).unwrap();
                loaded.accounts[index]
                    .orgs
                    .read(cx)
                    .shown()
                    .read(cx)
                    .org()
                    .cloned()
            })
        };
        cx.update(|cx| super::show_org(slot(SECOND), second_guest.clone(), cx));
        cx.update(|cx| super::show_org(slot(FIRST), first_guest.clone(), cx));
        cx.run_until_parked();
        assert_eq!(shown_org(FIRST, cx), Some(first_guest.clone()));
        assert_eq!(shown_org(SECOND, cx), Some(second_guest.clone()));

        // The window's org: the window goes to the home org.
        cx.update(|cx| super::set_org_active(slot(FIRST), first_guest.clone(), false, cx));
        cx.run_until_parked();
        let first_home = cx.update(|cx| first.read(cx).org().cloned());
        assert_eq!(shown_org(FIRST, cx), first_home);
        cx.update(|cx| {
            assert_eq!(accounts.read(cx).shown(cx), Some(first.clone()));
            assert!(first.read(cx).shown);
        });

        // An org an account behind the window shows: it goes home and stays behind.
        cx.update(|cx| super::set_org_active(slot(SECOND), second_guest.clone(), false, cx));
        cx.run_until_parked();
        let second_home = cx.update(|cx| second.read(cx).org().cloned());
        assert_eq!(shown_org(SECOND, cx), second_home);
        cx.update(|cx| assert_eq!(accounts.read(cx).shown(cx), Some(first.clone())));

        // Showing the account later never brings the org back.
        cx.update(|cx| super::show_account(slot(SECOND), cx));
        cx.run_until_parked();
        cx.update(|cx| assert_eq!(accounts.read(cx).shown(cx), Some(second.clone())));

        // Nor does a toast from before: its account shows, in its home org.
        let chat = Some("19:old@thread.v2".to_owned());
        cx.update(|cx| super::open_in_org(slot(FIRST), first_guest.clone(), chat, cx));
        cx.run_until_parked();
        assert_eq!(shown_org(FIRST, cx), first_home);
        cx.update(|cx| assert_eq!(accounts.read(cx).shown(cx), Some(first.clone())));
    }

    #[gpui_kit::test]
    fn the_account_rail_setting_is_saved_for_the_whole_app(cx: &mut TestAppContext) {
        let folder = tempfile::tempdir().unwrap();
        let (_accounts, _first, _second, path) = two_listed_accounts(folder.path(), cx);
        cx.update(|cx| assert!(!super::account_rail_saved(cx), "off by default"));
        cx.update(|cx| super::set_account_rail(true, cx));
        cx.run_until_parked();
        cx.update(|cx| assert!(super::account_rail_saved(cx)));
        assert!(Accounts::load(&path).unwrap().account_rail);
        cx.update(|cx| super::set_account_rail(false, cx));
        cx.run_until_parked();
        assert!(!Accounts::load(&path).unwrap().account_rail);
    }

    #[gpui_kit::test]
    fn the_account_tabs_setting_is_saved_for_the_whole_app(cx: &mut TestAppContext) {
        let folder = tempfile::tempdir().unwrap();
        let (_accounts, _first, _second, path) = two_listed_accounts(folder.path(), cx);
        cx.update(|cx| assert!(!super::account_tabs_saved(cx), "off by default"));
        cx.update(|cx| super::set_account_tabs(true, cx));
        cx.run_until_parked();
        cx.update(|cx| assert!(super::account_tabs_saved(cx)));
        assert!(Accounts::load(&path).unwrap().account_tabs);
        cx.update(|cx| super::set_account_tabs(false, cx));
        cx.run_until_parked();
        assert!(!Accounts::load(&path).unwrap().account_tabs);
    }

    #[gpui_kit::test]
    fn settings_sign_out_starts_in_the_org_the_account_shows(cx: &mut TestAppContext) {
        let (_accounts, first, second) = two_accounts(cx);
        let second_guest = guest(&second, cx);
        cx.update(|cx| super::show_org(slot(SECOND), second_guest, cx));
        cx.update(|cx| super::show_account(slot(FIRST), cx));
        cx.run_until_parked();
        cx.update(|cx| {
            let settings = super::account_settings(cx);
            assert_eq!(settings[0].shown, first);
            assert_eq!(settings[1].row.slot, slot(SECOND));
            assert_ne!(settings[1].shown, second, "its guest org");
            assert_eq!(super::slot_of(&settings[1].shown, cx), slot(SECOND));
        });
    }

    #[gpui_kit::test]
    fn an_org_in_a_call_stays_shown_until_the_call_ends(cx: &mut TestAppContext) {
        let (accounts, first, _second) = two_accounts(cx);
        let first_guest = guest(&first, cx);
        cx.update(|cx| super::show_org(slot(FIRST), first_guest.clone(), cx));
        cx.run_until_parked();
        let guest_state = cx.update(|cx| accounts.read(cx).shown(cx).unwrap());
        assert_ne!(guest_state, first);
        let _control = start_call(&guest_state, cx);
        cx.update(|cx| super::set_org_active(slot(FIRST), first_guest.clone(), false, cx));
        cx.run_until_parked();
        cx.update(|cx| assert_eq!(accounts.read(cx).shown(cx), Some(guest_state.clone())));

        cx.update(|cx| {
            guest_state.update(cx, |state, cx| {
                state.call = None;
                cx.emit(AppEvent::Call);
            })
        });
        cx.run_until_parked();
        cx.update(|cx| assert_eq!(accounts.read(cx).shown(cx), Some(first.clone())));
    }

    #[gpui_kit::test]
    fn a_sign_out_forgets_the_orgs_turned_off_and_a_list_from_start_counts(
        cx: &mut TestAppContext,
    ) {
        let (accounts, first, _second) = two_accounts(cx);
        let first_guest = guest(&first, cx);
        cx.update(|cx| {
            first.update(cx, |state, cx| {
                state
                    .org_unread
                    .insert(first_guest.id.clone(), ["chat-a".to_owned()].into());
                cx.emit(AppEvent::Status);
            })
        });
        cx.run_until_parked();
        let unread = cx.update(|cx| super::rows(cx)[0].unread);
        let guest_unread = cx.update(|cx| first.read(cx).org_unread[&first_guest.id].len());

        // At start the list comes after the accounts opened: showing one counts with it.
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join(ACCOUNTS_FILE);
        let mut list = Accounts {
            slots: vec![slot(FIRST), slot(SECOND)],
            shown: slot(FIRST),
            ..Accounts::default()
        };
        list.set_org_active(&slot(FIRST), &first_guest.id, false);
        cx.update(|cx| {
            accounts.update(cx, |accounts, cx| {
                accounts.keep_list(list, Some(path.clone()), demo_opener());
                accounts.show(0, cx);
            })
        });
        cx.run_until_parked();
        assert_eq!(
            cx.update(|cx| super::rows(cx)[0].unread),
            unread - guest_unread
        );

        cx.update(|cx| super::forget_inactive_orgs(&slot(FIRST), cx));
        cx.update(|cx| assert!(super::is_org_active(&slot(FIRST), &first_guest, cx)));
        assert!(Accounts::load(&path).unwrap().inactive_orgs.is_empty());
    }
}
