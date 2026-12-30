use std::sync::Arc;

use gpui_kit::{AppContext as _, Entity, TestAppContext};
use store::Store;
use store::account::Account;

use super::{LoadedAccounts, any_in_call, call_or_shown, install, states};
use crate::app_state::{AppEvent, AppHandle, AppState, Mode};
use crate::loaded_orgs::GuestSetup;
use crate::org_actions::{OpenTarget, OrgRequest};

const MODE: Mode = Mode {
    demo: true,
    read_only: false,
    no_window: false,
    demo_sync: None,
    context: state::account_context::TeamsContext::Work,
    needs_email_prompt: false,
    demo_downloads: false,
};

fn setup() -> GuestSetup {
    GuestSetup {
        account: Account::named("loaded-accounts-test").unwrap(),
        mode: MODE,
        database: None,
        start_org: None,
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        browser: None,
        #[cfg(windows)]
        task_dialog_host: None,
        web_pages: None,
        diagnostics: Default::default(),
    }
}

/// Two accounts with the first in the window. Only the second one has the demo chats.
fn two_accounts(
    cx: &mut TestAppContext,
) -> (Entity<LoadedAccounts>, Entity<AppState>, Entity<AppState>) {
    cx.update(gpui_kit::init);
    let loaded = cx.update(|cx| {
        let store = Store::open_in_memory().unwrap();
        crate::demo::seed(&store);
        let [first, second] = [Store::open_in_memory().unwrap(), store]
            .map(|store| cx.new(|_| AppState::new(Arc::new(store), MODE)));
        let accounts = install(first.clone(), setup(), cx);
        accounts.update(cx, |accounts, cx| accounts.add(second.clone(), setup(), cx));
        (accounts, first, second)
    });
    cx.run_until_parked();
    loaded
}

fn start_call(state: &Entity<AppState>, cx: &mut TestAppContext) -> calling::CallControl {
    let (handle, control) = calling::call_channel();
    let call = crate::call::ActiveCall::new(
        1,
        crate::call::CallModel::meeting("Standup", false),
        handle.commands,
        None,
        handle.video,
    );
    state.update(cx, |state, cx| {
        state.call = Some(call);
        cx.emit(AppEvent::Call);
    });
    cx.run_until_parked();
    control
}

#[gpui_kit::test]
fn an_account_behind_the_window_comes_to_the_front_when_asked_for(cx: &mut TestAppContext) {
    let (accounts, first, second) = two_accounts(cx);
    cx.update(|cx| {
        assert_eq!(accounts.read(cx).shown(cx), first);
        assert_eq!(states(cx), [first.clone(), second.clone()]);
        assert!(first.read(cx).shown && !second.read(cx).shown);
    });
    second.update(cx, |_, cx| cx.emit(AppEvent::ShowConversation));
    cx.run_until_parked();
    cx.update(|cx| {
        assert_eq!(accounts.read(cx).shown(cx), second);
        assert!(second.read(cx).shown && !first.read(cx).shown);
        assert_eq!(cx.global::<AppHandle>().0, second);
    });
}

#[gpui_kit::test]
fn a_chat_only_another_account_has_opens_there(cx: &mut TestAppContext) {
    let (accounts, first, second) = two_accounts(cx);
    for (chat, shown) in [
        ("19:nobody-has-it@thread.v2", &first),
        ("demo-chat-priya", &second),
    ] {
        let target = OpenTarget::Conversation(chat.to_owned());
        first.update(cx, |_, cx| cx.emit(AppEvent::Org(OrgRequest::Open(target))));
        cx.run_until_parked();
        cx.update(|cx| assert_eq!(accounts.read(cx).shown(cx), *shown, "{chat}"));
    }
}

#[gpui_kit::test]
fn one_account_has_the_call_and_another_one_can_take_over(cx: &mut TestAppContext) {
    let (_accounts, first, second) = two_accounts(cx);
    let mut control = start_call(&second, cx);
    cx.update(|cx| {
        assert!(any_in_call(cx));
        assert!(first.read(cx).call_elsewhere && !second.read(cx).call_elsewhere);
        assert_eq!(call_or_shown(cx), Some(second.clone()));
    });
    first.update(cx, |_, cx| {
        cx.emit(AppEvent::Org(OrgRequest::HangUpElsewhere))
    });
    cx.run_until_parked();
    assert_eq!(
        control.try_recv_command(),
        Some(calling::CallCommand::Hangup)
    );
    second.update(cx, |state, cx| {
        state.call = None;
        cx.emit(AppEvent::Call);
    });
    cx.run_until_parked();
    cx.update(|cx| {
        assert!(!first.read(cx).call_elsewhere);
        assert_eq!(call_or_shown(cx), Some(first.clone()));
    });
}
