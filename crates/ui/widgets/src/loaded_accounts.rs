//! The accounts loaded in the window, as the features see them. The shell keeps them and
//! installs the hooks; without them, as in a test of one feature, no account is listed and the
//! actions do nothing.

use app_base::accounts::Slot;
use app_base::orgs::Org;
use gpui_kit::*;

use crate::app_state::AppState;

/// One loaded account as the account menu lists it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AccountRow {
    pub index: usize,
    /// Which account it is; a click targets this, as positions move when accounts go.
    pub slot: Slot,
    /// The signed-in address, else the signed-in name, else a text that says nobody is.
    pub label: String,
    /// Someone is signed in to the account's home org. One nobody is signed in to yet may be
    /// removed from the list: it has nothing to sign out.
    pub signed_in: bool,
    /// Chats with new messages across the account's orgs.
    pub unread: usize,
    pub shown: bool,
}

/// One org of a loaded account, in the account menu's org order.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OrgRow {
    pub org: Org,
    /// Chats with new messages in the org.
    pub unread: usize,
    /// The org the account shows; the window's org when the account is shown.
    pub active: bool,
    /// The org needs the user to sign in again.
    pub sign_in: bool,
}

/// A loaded account with its orgs, for the experimental account rail.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AccountOrgs {
    pub row: AccountRow,
    /// Who is signed in to the account's home org: user id and name, for its picture.
    pub me: Option<(String, String)>,
    /// The name of the account's home org, if known.
    pub home_org: Option<String>,
    /// Its orgs as the account menu lists them; none when the account has only its home org.
    pub orgs: Vec<OrgRow>,
}

/// One loaded account's per-module unread, for the expanded account tab.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AccountModuleCounts {
    pub activity: usize, // activity-center unread of the account
    pub chat: usize,     // == AccountRow::unread
    pub teams: usize,    // channel/team unread beyond chats, when the state exposes one
    pub calendar: usize, // pending reminders/reminders-awaiting-response
    pub calls: usize,    // an active call on the account, when its state holds one
    pub agents: usize,   // pending agent proposals (first account only, per PR limit)
}

/// One loaded account as Settings > Accounts and orgs lists it.
pub struct AccountSettings {
    pub row: AccountRow,
    /// Who is signed in to the account's home org, if known.
    pub name: Option<String>,
    /// The org the account shows: its sign-out starts there, as the profile menu's does.
    pub shown: Entity<AppState>,
    /// Every org of the account, in the profile menu's order, with whether it is on.
    pub orgs: Vec<(Org, bool)>,
}

/// Installed by the shell with the loaded accounts.
#[derive(Clone, Copy)]
pub struct AccountHooks {
    pub all_states: fn(&App) -> Vec<Entity<AppState>>,
    pub homes: fn(&App) -> Vec<Entity<AppState>>,
    pub rows: fn(&App) -> Vec<AccountRow>,
    pub accounts_with_orgs: fn(&App) -> Vec<AccountOrgs>,
    pub account_settings: fn(&App) -> Vec<AccountSettings>,
    pub module_counts: fn(&App) -> Vec<(Slot, AccountModuleCounts)>,
    pub show_account: fn(Slot, &mut App),
    pub open_in_org: fn(Slot, Org, Option<String>, &mut App),
    pub open_account: fn(&str, &mut App),
    pub next_account_to_add: fn(&App) -> Option<Slot>,
    pub add_account: fn(&mut App),
    pub close_account: fn(Slot, &mut App),
    pub is_org_active: fn(&Slot, &Org, &App) -> bool,
    pub set_org_active: fn(Slot, Org, bool, &mut App),
    pub account_rail_saved: fn(&App) -> bool,
    pub set_account_rail: fn(bool, &mut App),
    pub account_tabs_saved: fn(&App) -> bool,
    pub set_account_tabs: fn(bool, &mut App),
    pub expanded_tabs_saved: fn(&App) -> bool,
    pub set_expanded_tabs: fn(bool, &mut App),
    pub observe: fn(Box<dyn Fn(&mut App)>, &mut App) -> Option<Subscription>,
}

impl Global for AccountHooks {}

fn hooks(cx: &App) -> Option<AccountHooks> {
    cx.try_global::<AccountHooks>().copied()
}

/// Whether the shell loads accounts at all.
pub fn installed(cx: &App) -> bool {
    cx.has_global::<AccountHooks>()
}

/// Every loaded org of every account: each account's home org first, then its guest orgs.
pub fn all_states(cx: &App) -> Vec<Entity<AppState>> {
    hooks(cx).map_or_else(Vec::new, |hooks| (hooks.all_states)(cx))
}

/// Every loaded account's home org: rings and meeting reminders come from these.
pub fn homes(cx: &App) -> Vec<Entity<AppState>> {
    hooks(cx).map_or_else(Vec::new, |hooks| (hooks.homes)(cx))
}

/// The loaded accounts in the order they were opened, for the account menu.
pub fn rows(cx: &App) -> Vec<AccountRow> {
    hooks(cx).map_or_else(Vec::new, |hooks| (hooks.rows)(cx))
}

/// The loaded accounts with their orgs, in the account menu's order.
pub fn accounts_with_orgs(cx: &App) -> Vec<AccountOrgs> {
    hooks(cx).map_or_else(Vec::new, |hooks| (hooks.accounts_with_orgs)(cx))
}

/// The loaded accounts with all their orgs, the ones turned off too.
pub fn account_settings(cx: &App) -> Vec<AccountSettings> {
    hooks(cx).map_or_else(Vec::new, |hooks| (hooks.account_settings)(cx))
}

/// Every loaded account's per-module unread, in the account menu's order. Computed on demand:
/// nothing is kept between calls.
pub fn module_counts(cx: &App) -> Vec<(Slot, AccountModuleCounts)> {
    hooks(cx).map_or_else(Vec::new, |hooks| (hooks.module_counts)(cx))
}

/// Shows the loaded account of `slot` in the window, in the org it showed last. Deferred.
pub fn show_account(slot: Slot, cx: &mut App) {
    if let Some(hooks) = hooks(cx) {
        (hooks.show_account)(slot, cx);
    }
}

/// Shows `org` of the loaded account of `slot` in the window, showing that account first when
/// another one is shown. Deferred.
pub fn show_org(slot: Slot, org: Org, cx: &mut App) {
    open_in_org(slot, org, None, cx);
}

/// Shows `org` of the loaded account of `slot` like [`show_org`], and opens `conversation` there.
pub fn open_in_org(slot: Slot, org: Org, conversation: Option<String>, cx: &mut App) {
    if let Some(hooks) = hooks(cx) {
        (hooks.open_in_org)(slot, org, conversation, cx);
    }
}

/// `--account`: shows that account, after opening it when it is not loaded yet. Deferred.
pub fn open_account(name: &str, cx: &mut App) {
    if let Some(hooks) = hooks(cx) {
        (hooks.open_account)(name, cx);
    }
}

/// The account "Add another account" would open, `None` when it cannot add one.
pub fn next_account_to_add(cx: &App) -> Option<Slot> {
    (hooks(cx)?.next_account_to_add)(cx)
}

/// "Add another account": opens a new account beside the others and shows it. Deferred.
pub fn add_account(cx: &mut App) {
    if let Some(hooks) = hooks(cx) {
        (hooks.add_account)(cx);
    }
}

/// Closes the loaded account of `slot`. Deferred.
pub fn close_account(slot: Slot, cx: &mut App) {
    if let Some(hooks) = hooks(cx) {
        (hooks.close_account)(slot, cx);
    }
}

/// Whether `org` of the account of `slot` is on in Settings > Accounts and orgs: an org that is
/// off sends no notifications and leaves the profile menu and the rail, as in Teams.
pub fn is_org_active(slot: &Slot, org: &Org, cx: &App) -> bool {
    hooks(cx).is_none_or(|hooks| (hooks.is_org_active)(slot, org, cx))
}

/// Turns `org` of the account of `slot` on or off, see [`is_org_active`]. Deferred.
pub fn set_org_active(slot: Slot, org: Org, active: bool, cx: &mut App) {
    if let Some(hooks) = hooks(cx) {
        (hooks.set_org_active)(slot, org, active, cx);
    }
}

/// The account `state` belongs to, as the account list names it.
pub fn slot_of(state: &Entity<AppState>, cx: &App) -> Slot {
    app_base::accounts::slot_of(&state.read(cx).account)
}

/// Renders the observing view again when the loaded accounts change.
pub fn observe<T: 'static>(cx: &mut Context<T>) -> Option<Subscription> {
    let hooks = hooks(cx)?;
    let view = cx.weak_entity();
    let changed = move |cx: &mut App| {
        view.update(cx, |_, cx| cx.notify()).ok();
    };
    (hooks.observe)(Box::new(changed), cx)
}

/// Turns on the experimental account group at the bottom of the rail for one run; Settings >
/// Accounts and orgs turns it on for good. Not a Teams feature: Teams switches accounts and orgs
/// from the profile picture menu.
pub const ACCOUNT_RAIL_FLAG: &str = "--experimental-account-rail";

/// Present when the app started with [`ACCOUNT_RAIL_FLAG`].
struct AccountRail;

impl Global for AccountRail {}

pub fn enable_account_rail(cx: &mut App) {
    cx.set_global(AccountRail);
}

/// Whether the start flag turns the account group on for this run, whatever the setting says.
pub fn account_rail_forced(cx: &App) -> bool {
    cx.has_global::<AccountRail>()
}

/// Whether the experimental account group shows in the rail, as saved for the whole app.
pub fn account_rail_saved(cx: &App) -> bool {
    hooks(cx).is_some_and(|hooks| (hooks.account_rail_saved)(cx))
}

/// Whether the rail shows the account group: the start flag, else Settings > Accounts and orgs.
pub fn account_rail_on(cx: &App) -> bool {
    account_rail_forced(cx) || account_rail_saved(cx)
}

/// Saves whether the account group shows in the rail. Deferred.
pub fn set_account_rail(on: bool, cx: &mut App) {
    if let Some(hooks) = hooks(cx) {
        (hooks.set_account_rail)(on, cx);
    }
}

/// Turns on the experimental account tab bar in the title bar for one run; Settings >
/// Accounts and orgs turns it on for good. Not a Teams feature: Teams switches accounts from
/// the profile picture menu.
pub const ACCOUNT_TABS_FLAG: &str = "--experimental-account-tabs";

/// Present when the app started with [`ACCOUNT_TABS_FLAG`].
struct AccountTabs;

impl Global for AccountTabs {}

pub fn enable_account_tabs(cx: &mut App) {
    cx.set_global(AccountTabs);
}

/// Whether the start flag turns the account tabs on for this run, whatever the setting says.
pub fn account_tabs_forced(cx: &App) -> bool {
    cx.has_global::<AccountTabs>()
}

/// Whether the account tabs are on, as saved for the whole app.
pub fn account_tabs_saved(cx: &App) -> bool {
    hooks(cx).is_some_and(|hooks| (hooks.account_tabs_saved)(cx))
}

/// Whether the title bar shows the account tabs: the start flag, else Settings > Accounts and orgs.
pub fn account_tabs_on(cx: &App) -> bool {
    account_tabs_forced(cx) || account_tabs_saved(cx)
}

/// Saves whether the title bar shows the account tabs. Deferred.
pub fn set_account_tabs(on: bool, cx: &mut App) {
    if let Some(hooks) = hooks(cx) {
        (hooks.set_account_tabs)(on, cx);
    }
}

/// Turns on the expanded account tabs, with their per-module counts and the taller chrome, for
/// one run; Settings > Accounts and orgs turns them on for good. Not a Teams feature, like the
/// tabs themselves.
pub const EXPANDED_TABS_FLAG: &str = "--expanded-account-tabs";

/// Present when the app started with [`EXPANDED_TABS_FLAG`].
struct ExpandedTabs;

impl Global for ExpandedTabs {}

pub fn enable_expanded_tabs(cx: &mut App) {
    cx.set_global(ExpandedTabs);
}

/// Whether the start flag turns the expanded tabs on for this run, whatever the setting says.
pub fn expanded_tabs_forced(cx: &App) -> bool {
    cx.has_global::<ExpandedTabs>()
}

/// Whether the expanded tabs are on, as saved for the whole app.
pub fn expanded_tabs_saved(cx: &App) -> bool {
    hooks(cx).is_some_and(|hooks| (hooks.expanded_tabs_saved)(cx))
}

/// Whether the account tabs show expanded, with their per-module counts: the start flag, else
/// Settings > Accounts and orgs. Only meaningful while the account tabs show.
pub fn expanded_tabs_on(cx: &App) -> bool {
    expanded_tabs_forced(cx) || expanded_tabs_saved(cx)
}

/// Saves whether the account tabs show expanded. Deferred.
pub fn set_expanded_tabs(on: bool, cx: &mut App) {
    if let Some(hooks) = hooks(cx) {
        (hooks.set_expanded_tabs)(on, cx);
    }
}
