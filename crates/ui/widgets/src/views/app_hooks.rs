//! What the shell offers to the features below it: globals it sets, and actions that need its windows.

use std::sync::Arc;

use app_base::orgs::Org;
use gpui_kit::*;

use crate::activity_center::ActivityCenter;
use crate::app_state::AppState;
use crate::chat_list_width::ChatListWidth;
use crate::user_activity::UserInput;

/// What a window of its own shows: a chat, a channel or one thread of a channel.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct PopOutTarget {
    pub conversation_id: String,
    pub thread_root: Option<String>,
}

/// Installed by the shell. Without it, as in a test of one feature, the actions do nothing.
#[derive(Clone, Copy)]
pub struct AppHooks {
    pub raise_meeting: fn(&Entity<AppState>, &mut App),
    pub pop_out: fn(&Entity<AppState>, &PopOutTarget, &mut App),
    /// What the active chat window of an org shows. `None` while no such window is active.
    pub active_pop_out: fn(&Entity<AppState>, &mut App) -> Option<PopOutTarget>,
    pub main_window: fn(&App) -> Option<AnyWindowHandle>,
    /// The loaded orgs, the home org first.
    pub loaded_orgs: fn(&App) -> Vec<Entity<AppState>>,
    /// The home org of every account, in the order of the profile menu.
    pub accounts: fn(&App) -> Vec<Entity<AppState>>,
    pub show_account: fn(&Entity<AppState>, &mut App),
    /// Switches a guest org of this account's home org on or off.
    pub set_org_on: fn(&Entity<AppState>, &Org, bool, &mut App),
    /// False when the app runs on one account alone.
    pub can_add_account: fn(&App) -> bool,
    pub add_account: fn(&mut App),
    pub activity_for: fn(&Entity<AppState>, &App) -> Option<Entity<ActivityCenter>>,
    /// The same, made when the org never showed.
    pub open_activity:
        fn(&Entity<AppState>, &mut Window, &mut App) -> Option<Entity<ActivityCenter>>,
    pub confirm_sign_out: fn(&Entity<AppState>, &mut Window, &mut App),
    /// True when a quit now would show a question first.
    pub quit_would_ask: fn(&App) -> bool,
    /// Quits, or asks in the main window first.
    pub request_quit: fn(&mut App),
}

impl Global for AppHooks {}

pub fn raise_meeting(state: &Entity<AppState>, cx: &mut App) {
    if let Some(hooks) = cx.try_global::<AppHooks>().copied() {
        (hooks.raise_meeting)(state, cx);
    }
}

/// Opens a chat or a channel in a window of its own.
pub fn pop_out_conversation(state: &Entity<AppState>, conversation_id: &str, cx: &mut App) {
    let target = PopOutTarget {
        conversation_id: conversation_id.to_owned(),
        thread_root: None,
    };
    pop_out(state, &target, cx);
}

pub fn pop_out(state: &Entity<AppState>, target: &PopOutTarget, cx: &mut App) {
    if let Some(hooks) = cx.try_global::<AppHooks>().copied() {
        (hooks.pop_out)(state, target, cx);
    }
}

pub fn active_pop_out(state: &Entity<AppState>, cx: &mut App) -> Option<PopOutTarget> {
    let hooks = cx.try_global::<AppHooks>().copied()?;
    (hooks.active_pop_out)(state, cx)
}

pub fn loaded_orgs(cx: &App) -> Vec<Entity<AppState>> {
    cx.try_global::<AppHooks>()
        .map(|hooks| (hooks.loaded_orgs)(cx))
        .unwrap_or_default()
}

pub fn accounts(cx: &App) -> Vec<Entity<AppState>> {
    cx.try_global::<AppHooks>()
        .map(|hooks| (hooks.accounts)(cx))
        .unwrap_or_default()
}

pub fn show_account(home: &Entity<AppState>, cx: &mut App) {
    if let Some(hooks) = cx.try_global::<AppHooks>().copied() {
        (hooks.show_account)(home, cx);
    }
}

pub fn set_org_on(home: &Entity<AppState>, org: &Org, on: bool, cx: &mut App) {
    if let Some(hooks) = cx.try_global::<AppHooks>().copied() {
        (hooks.set_org_on)(home, org, on, cx);
    }
}

pub fn can_add_account(cx: &App) -> bool {
    cx.try_global::<AppHooks>()
        .is_some_and(|hooks| (hooks.can_add_account)(cx))
}

pub fn add_account(cx: &mut App) {
    if let Some(hooks) = cx.try_global::<AppHooks>().copied() {
        (hooks.add_account)(cx);
    }
}

/// The activity feed of `state`, once its views exist.
pub fn activity_for(state: &Entity<AppState>, cx: &App) -> Option<Entity<ActivityCenter>> {
    (cx.try_global::<AppHooks>()?.activity_for)(state, cx)
}

/// The activity feed of a loaded org, also of one that never showed.
pub fn open_activity(
    state: &Entity<AppState>,
    window: &mut Window,
    cx: &mut App,
) -> Option<Entity<ActivityCenter>> {
    let hooks = cx.try_global::<AppHooks>().copied()?;
    (hooks.open_activity)(state, window, cx)
}

pub fn confirm_sign_out(state: &Entity<AppState>, window: &mut Window, cx: &mut App) {
    if let Some(hooks) = cx.try_global::<AppHooks>().copied() {
        (hooks.confirm_sign_out)(state, window, cx);
    }
}

pub fn quit_would_ask(cx: &App) -> bool {
    cx.try_global::<AppHooks>()
        .is_some_and(|hooks| (hooks.quit_would_ask)(cx))
}

pub fn request_quit(cx: &mut App) {
    if let Some(hooks) = cx.try_global::<AppHooks>().copied() {
        (hooks.request_quit)(cx);
    }
}

pub fn main_window(cx: &App) -> Option<AnyWindowHandle> {
    (cx.try_global::<AppHooks>()?.main_window)(cx)
}

pub struct UserInputHandle(pub Arc<UserInput>);

impl Global for UserInputHandle {}

pub struct UserActive(pub tokio::sync::watch::Receiver<bool>);

impl Global for UserActive {}

/// The width while the edge is dragged, for the views that wrap text to it. The app state only
/// gets it on release.
#[derive(Default)]
pub struct LiveChatListWidth(pub Option<ChatListWidth>);

impl Global for LiveChatListWidth {}
