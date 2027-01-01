use std::sync::Arc;

use gpui_kit::{AppContext as _, Entity, TestAppContext};
use store::Store;
use store::account::Account;

use app_base::accounts::Accounts;
use app_base::user_activity::UserInput;
use gpui_kit::{Context, IntoElement, ParentElement as _, Render, Styled as _, Window, div};

use super::{
    LoadedAccounts, Opener, add_account, any_in_call, call_or_shown, can_add_account, homes,
    install, show_account, states,
};
use crate::app_state::{AppEvent, AppHandle, AppState, Mode};
use crate::loaded_orgs::GuestSetup;
use crate::org_actions::{OpenTarget, OrgRequest};
use crate::views::org_activity::{OTHER_ORGS_TAG, OrgActivityBar};
use crate::views::shell::install_globals;
use crate::views::status_menu::own_status_button;

const MODE: Mode = Mode {
    demo: true,
    read_only: false,
    no_window: false,
    demo_sync: None,
    context: state::account_context::TeamsContext::Work,
    needs_email_prompt: false,
    demo_downloads: false,
};

fn setup(account: &str) -> GuestSetup {
    GuestSetup {
        account: Account::named(account).unwrap(),
        mode: MODE,
        database: None,
        start_org: None,
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        browser: None,
        #[cfg(any(windows, target_os = "macos"))]
        webview: None,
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
        let accounts = install(first.clone(), setup("first"), cx);
        accounts.update(cx, |accounts, cx| {
            accounts.add(second.clone(), setup("second"), cx)
        });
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

#[gpui_kit::test]
fn an_added_account_comes_to_the_window_and_the_list_keeps_it(cx: &mut TestAppContext) {
    let folder = tempfile::tempdir().unwrap();
    let file = folder.path().join("accounts.json");
    let (accounts, first, second) = two_accounts(cx);
    for (state, name) in [(&first, "first"), (&second, "second")] {
        state.update(cx, |state, _| state.account = Account::named(name).unwrap());
    }
    let mut list = Accounts::only(Some("first".to_owned()));
    list.add(Some("second".to_owned()));
    list.show(Some("second".to_owned()));
    cx.executor().allow_parking();
    cx.update(|cx| {
        // The demo gives the agents of its first account access.
        super::start_agents(&first, cx);
        super::start_agents(&second, cx);
        assert!(!can_add_account(cx));
        let opener = Opener {
            list,
            file: Some(file.clone()),
            arguments: crate::Arguments {
                demo: true,
                ..Default::default()
            },
            user_input: UserInput::new(),
            on_exit: Default::default(),
        };
        accounts.update(cx, |accounts, cx| {
            accounts.load_others(opener, Vec::new(), cx)
        });
        assert_eq!(accounts.read(cx).shown(cx), second);
        show_account(&first, cx);
        assert_eq!(accounts.read(cx).shown(cx), first);
        assert!(can_add_account(cx));
        add_account(cx);
    });
    cx.run_until_parked();
    cx.update(|cx| {
        let homes = homes(cx);
        assert_eq!(homes.len(), 3);
        assert_eq!(accounts.read(cx).shown(cx), homes[2]);
        homes[2]
            .read(cx)
            .store
            .set_meta("appearance.settings", "dark")
            .unwrap();
        let agents = crate::agent_api::of(&homes[2].read(cx).store, cx);
        assert!(agents.is_some(), "agents can work in it at once");
        assert!(!crate::agent_api::policy(&homes[2].read(cx).store, cx).enabled);
        let shared = first.read(cx).store.meta("appearance.settings").unwrap();
        assert_eq!(shared.as_deref(), Some("dark"));
    });
    let saved = Accounts::load(&file, |_| None);
    assert_eq!(saved.slots().len(), 3);
    assert_eq!(saved.shown_index(), 2);
}

struct Bar(Entity<AppState>);

impl Render for Bar {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let button = own_status_button(&self.0, self.0.read(cx), cx);
        div().size_full().children(button)
    }
}

#[gpui_kit::test]
fn an_account_that_is_not_signed_in_has_the_menu_that_leads_back(cx: &mut TestAppContext) {
    let (_, first, _second) = two_accounts(cx);
    let bar = first.clone();
    let (_, window) = cx.add_window_view(|_, _| Bar(bar));
    let shown = |window: &mut gpui_kit::VisualTestContext| {
        window.update(|window, cx| {
            window.refresh();
            window.draw(cx).clear(cx);
        });
        window.debug_bounds("shell/title-bar/own-status").is_some()
    };
    assert!(!shown(window), "one account alone waits without a menu");
    window.update(|_, cx| install_globals(&first, UserInput::new(), cx));
    assert!(shown(window));
}

#[gpui_kit::test]
fn a_link_opened_while_the_state_changes_reaches_the_browser(cx: &mut TestAppContext) {
    let (_, first, _second) = two_accounts(cx);
    cx.update(|cx| install_globals(&first, UserInput::new(), cx));
    let sheet = "https://contoso.sharepoint.com/sites/Dev/costs.xlsx";
    first.update(cx, |_, cx| app_base::open_link::open_url(cx, sheet));
    cx.run_until_parked();
    assert_eq!(cx.opened_url(), Some(format!("{sheet}?web=1")));
}

#[gpui_kit::test]
fn the_app_bar_shows_and_pins_the_activity_of_another_account(cx: &mut TestAppContext) {
    let (accounts, first, second) = two_accounts(cx);
    for (state, name) in [(&first, "first"), (&second, "second")] {
        state.update(cx, |state, _| state.account = Account::named(name).unwrap());
    }
    cx.update(|cx| install_globals(&first, UserInput::new(), cx));
    let bar = cx.new(|_| OrgActivityBar::new(first.clone()));
    let shown = bar.clone();
    let (_, window) = cx.add_window_view(|_, _| Corner(shown));
    let press = |window: &mut gpui_kit::VisualTestContext, tag: &'static str| {
        draw(window);
        let bounds = window
            .debug_bounds(tag)
            .unwrap_or_else(|| panic!("{tag} is not there"));
        window.simulate_click(bounds.center(), Default::default());
        draw(window);
    };
    let there = |window: &mut gpui_kit::VisualTestContext, tag: &'static str| {
        draw(window);
        window.debug_bounds(tag).is_some()
    };
    const UNREAD_CHATS: &str = "rail.unread_chats-second/";
    assert!(!there(window, UNREAD_CHATS));
    press(window, OTHER_ORGS_TAG);
    assert!(there(window, UNREAD_CHATS));

    press(window, "org-pin/second/");
    assert!(!there(window, UNREAD_CHATS), "the panel closes");
    let saved = first.read_with(window, |state, _| {
        state.store.meta("appearance.pinned_orgs").unwrap()
    });
    assert_eq!(saved.as_deref(), Some("second/"));
    press(window, OTHER_ORGS_TAG);
    assert!(
        !there(window, UNREAD_CHATS),
        "a pinned org has a place of its own"
    );
    window.simulate_keystrokes("escape");
    press(window, "pinned-org/second/");
    press(window, UNREAD_CHATS);
    window.update(|_, cx| assert_eq!(accounts.read(cx).shown(cx), second));
}

struct Corner(Entity<OrgActivityBar>);

impl Render for Corner {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div().size_full().flex().items_end().child(self.0.clone())
    }
}

fn draw(window: &mut gpui_kit::VisualTestContext) {
    window.run_until_parked();
    window.update(|window, cx| {
        window.refresh();
        window.draw(cx).clear(cx);
    });
}

#[gpui_kit::test]
fn every_account_gets_agent_access_of_its_own(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    cx.update(gpui_kit::init);
    cx.update(|cx| {
        let [first, second] = ["first", "second"].map(|name| {
            let store = Arc::new(Store::open_in_memory().unwrap());
            cx.new(|_| {
                let mut state = AppState::new(store, Mode::default());
                state.account = Account::named(name).unwrap();
                state
            })
        });
        super::start_agents(&first, cx);
        super::start_agents(&second, cx);
        let accounts = install(first.clone(), setup("first"), cx);
        accounts.update(cx, |accounts, cx| {
            accounts.add(second.clone(), setup("second"), cx)
        });
        let [first, second] = [first, second].map(|state| state.read(cx).store.clone());
        crate::agent_api::update_policy(&second, cx, |policy| policy.write = true);
        assert!(crate::agent_api::policy(&second, cx).write);
        assert!(!crate::agent_api::policy(&second, cx).enabled);
        assert_eq!(
            crate::agent_api::policy(&first, cx),
            mcp::AgentPolicy::default()
        );
        assert_eq!(crate::agent_api::command_account(&first, cx), None);
        let command = crate::agent_api::command_account(&second, cx);
        assert_eq!(command.as_deref(), Some("teams --account second"));
    });
}
