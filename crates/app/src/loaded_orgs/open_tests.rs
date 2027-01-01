//! `--open-conversation` and its siblings, forwarded to the app that already runs.

use std::cell::Cell;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use app_base::orgs::Org;
use app_ui_kit::render::hooks::open_link;
use gpui_kit::base::Root;
use gpui_kit::component::WindowExt as _;
use gpui_kit::{
    AnyWindowHandle, AppContext as _, Entity, TestAppContext, VisualTestContext, WindowOptions,
};
use state::search_page::SearchTab;
use store::Store;
use store::account::Account;

use super::{GuestSetup, LoadedOrgs, install};
use crate::app_state::{AppEvent, AppState, Mode, Selection, test_engine};
use crate::call::CallRow;
use crate::call::remote_command::{LINK_WAIT, RemoteCommand};
use crate::demo;
use crate::loaded_accounts::MainRoot;
use crate::main_window;
use crate::notice::NoticeAction;
use crate::org_actions::{OpenTarget, OrgRequest};
use crate::settings_section::SettingsSection;
use crate::user_activity::UserInput;
use crate::views::app_hooks::{PopOutTarget, UserActive, active_pop_out, pop_out};
use crate::views::chat_pop_out::{ChatPopOutView, pop_out_new_chat, return_to_main_window};
use crate::views::conversation::ConversationView;
use crate::views::shell::{Startup, bind_keys, install_globals, notification_center};
use crate::views::shortcuts::SHORTCUTS;
use crate::views::sidebar::SidebarTab;

const OPEN_CHAT: &str = "demo-chat-priya";
const CHAT_WITH_MARA: &str = "demo-chat-mara";
const CHANNEL: &str = "demo-channel-1-1";
const NOTES: &str = "48:notes";
const GUEST_CHAT: &str = "19:demo-host-fab1@thread.v2";
const OTHER_GUEST_CHAT: &str = "19:demo-host-fab2@thread.v2";
const NEW_CHAT: &str = "19:new@thread.v2";

struct Running {
    orgs: Entity<LoadedOrgs>,
    home: Entity<AppState>,
    guest: Entity<AppState>,
}

impl Running {
    fn guest_org(&self, cx: &TestAppContext) -> Org {
        self.home.read_with(cx, |state, _| {
            let guest = state.orgs.list.iter().find(|org| org.guest);
            guest.expect("the guest org").clone()
        })
    }
}

/// The demo with the home org on screen, `OPEN_CHAT` open in it, and a guest org behind it.
fn running_app(cx: &mut TestAppContext) -> Running {
    cx.update(gpui_kit::init);
    let guest = org("00000000-0000-4000-8000-00000000fab1", "Fabrikam", true);
    let home_org = org("home", "Contoso", false);
    let mode = Mode {
        demo: true,
        ..Mode::default()
    };
    let (orgs, home) = cx.update(|cx| {
        crate::theme::apply(cx);
        let store = Store::open_in_memory().unwrap();
        demo::seed(&store);
        let home = cx.new(|_| AppState::new(Arc::new(store), mode));
        home.update(cx, |state, _| {
            state.orgs.list = vec![home_org.clone(), guest.clone()];
        });
        install_globals(&home, UserInput::new(), cx);
        crate::agents::install(home.clone(), cx);
        demo::start_session(&home, cx);
        let orgs = install(home.clone(), guest_setup(mode), cx);
        main_window::install(
            |cx| {
                let opened = gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                    cx.new(|cx| MainRoot::new(None, Startup::default(), window, cx))
                });
                Some(opened.expect("open the main window").0)
            },
            cx,
        );
        cx.on_window_closed(|cx, closed| {
            main_window::note_closed(closed, cx);
        })
        .detach();
        (orgs, home)
    });
    cx.run_until_parked();
    switch_to(&home, &guest, cx);
    let guest_state = orgs.read_with(cx, |orgs, _| orgs.shown().clone());
    switch_to(&guest_state, &home_org, cx);
    home.update(cx, |state, cx| {
        state.select(Selection::Chat(OPEN_CHAT.into()), cx)
    });
    cx.run_until_parked();
    Running {
        orgs,
        home,
        guest: guest_state,
    }
}

fn org(id: &str, name: &str, guest: bool) -> Org {
    Org {
        id: id.into(),
        name: name.into(),
        guest,
        member: false,
    }
}

fn guest_setup(mode: Mode) -> GuestSetup {
    GuestSetup {
        account: Account::named("open-target-test").unwrap(),
        mode,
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

fn switch_to(from: &Entity<AppState>, org: &Org, cx: &mut TestAppContext) {
    from.update(cx, |state, cx| state.switch_org(org, cx));
    cx.run_until_parked();
}

/// What the notification center does with a command of a second process.
fn forward(running: &Running, target: OpenTarget, cx: &mut TestAppContext) {
    let command = RemoteCommand::Open(target).encode();
    running
        .home
        .update(cx, |state, cx| state.run_remote_command(&command, cx));
    cx.run_until_parked();
}

fn conversation(id: &str) -> OpenTarget {
    OpenTarget::Conversation(id.to_owned())
}

fn shown_conversation(running: &Running, cx: &TestAppContext) -> Option<String> {
    running.orgs.read_with(cx, |orgs, cx| {
        let selection = orgs.shown().read(cx).selection.as_ref();
        selection.map(|selection| selection.conversation_id().to_owned())
    })
}

fn with_main_root<R>(
    cx: &mut TestAppContext,
    run: impl FnOnce(&mut MainRoot, &mut gpui_kit::App) -> R,
) -> R {
    cx.update(|cx| {
        let window = main_window::current(cx).expect("the main window is open");
        window
            .update(cx, |_, window, cx| {
                let root = window.root::<Root>().flatten().expect("a mounted window");
                let view = root.read(cx).view().clone().downcast::<MainRoot>();
                let main = view.expect("the main root is the main view");
                main.update(cx, |main, cx| run(main, cx))
            })
            .expect("the main window lives")
    })
}

fn shown_tab(cx: &mut TestAppContext) -> SidebarTab {
    with_main_root(cx, |root, cx| root.shown.read(cx).sidebar().read(cx).tab())
}

fn sync_new_chat(state: &Entity<AppState>, cx: &mut TestAppContext) {
    sync_chat(state, NEW_CHAT, cx);
}

fn sync_chat(state: &Entity<AppState>, id: &str, cx: &mut TestAppContext) {
    state.update(cx, |state, cx| {
        let mut chat = state.sidebar.chats[0].clone();
        chat.id = id.to_owned();
        state.sidebar.chats.push(chat);
        cx.emit(AppEvent::Sidebar);
    });
    cx.run_until_parked();
}

fn notice(state: &Entity<AppState>, cx: &TestAppContext) -> Option<String> {
    state.read_with(cx, |state, _| {
        state.notice.as_ref().map(|notice| notice.text.clone())
    })
}

#[gpui_kit::test]
fn a_forwarded_target_opens_in_the_org_that_has_it(cx: &mut TestAppContext) {
    let running = running_app(cx);
    let (third_chat, second_channel) = running.home.read_with(cx, |state, _| {
        let mut channels = state.sidebar.teams.iter().flat_map(|team| &team.channels);
        (
            state.sidebar.chats[2].id.clone(),
            channels.nth(1).expect("a second channel").id.clone(),
        )
    });
    for (target, opened, org) in [
        (conversation(CHANNEL), CHANNEL, &running.home),
        (conversation(OPEN_CHAT), OPEN_CHAT, &running.home),
        (OpenTarget::Chat(2), &third_chat, &running.home),
        (OpenTarget::Channel(1), &second_channel, &running.home),
        (conversation(GUEST_CHAT), GUEST_CHAT, &running.guest),
        (conversation(CHANNEL), CHANNEL, &running.home),
    ] {
        forward(&running, target.clone(), cx);
        assert_eq!(
            shown_conversation(&running, cx).as_deref(),
            Some(opened),
            "{target:?}"
        );
        let shown = running.orgs.read_with(cx, |orgs, _| orgs.shown().clone());
        assert!(shown == *org, "{target:?} shows the wrong org");
    }
}

fn toasts(cx: &mut TestAppContext) -> usize {
    cx.run_until_parked();
    cx.executor().advance_clock(Duration::from_secs(1));
    cx.run_until_parked();
    cx.update(|cx| {
        let window = main_window::current(cx).expect("the main window is open");
        window
            .update(cx, |_, window, cx| {
                window.draw(cx).clear(cx);
                window.notifications(cx).len()
            })
            .unwrap()
    })
}

/// An agent works with the home org also while the window shows another one.
#[gpui_kit::test]
fn review_of_a_meeting_opens_the_calendar_of_its_org(cx: &mut TestAppContext) {
    let running = running_app(cx);
    switch_to(&running.home, &running.guest_org(cx), cx);
    // The user has not seen the other org since the start.
    with_main_root(cx, |root, _| {
        let shown = root.shown.clone();
        root.shells.retain(|(_, shell)| *shell == shown);
    });
    cx.update(|cx| {
        let review = NoticeAction::new("Review", |state, cx| state.open_calendar(cx));
        let text = "Agent proposes a meeting".to_owned();
        crate::agent_api::notices::raise(&running.home, text, Some(review), None, cx);
    });
    assert_eq!(toasts(cx), 1);
    running
        .guest
        .update(cx, |state, cx| state.run_notice_action(cx));
    cx.run_until_parked();
    let shown = running.orgs.read_with(cx, |orgs, _| orgs.shown().clone());
    assert!(shown == running.home);
    assert_eq!(shown_tab(cx), SidebarTab::Calendar);
    assert_eq!(toasts(cx), 0);
}

#[gpui_kit::test]
fn asking_for_the_calendar_leaves_a_page_that_covers_it(cx: &mut TestAppContext) {
    let running = running_app(cx);
    let ask = |cx: &mut TestAppContext| {
        running.home.update(cx, |state, cx| state.open_calendar(cx));
        cx.run_until_parked();
        assert_eq!(shown_tab(cx), SidebarTab::Calendar);
    };
    ask(cx);
    running.home.update(cx, |state, cx| {
        state.open_search_page("plan", SearchTab::Messages, cx)
    });
    cx.run_until_parked();
    ask(cx);
    assert!(
        running
            .home
            .read_with(cx, |state, _| state.search_page.is_none())
    );
}

/// The draft of an agent can exist only in its notice.
#[gpui_kit::test]
fn a_notice_stays_with_its_org_when_the_user_leaves_it(cx: &mut TestAppContext) {
    let running = running_app(cx);
    running.home.update(cx, |state, cx| {
        let open = NoticeAction::new("Open", |_, _| {});
        state.raise_lasting_notice(Duration::from_secs(120), "Draft".into(), open, cx);
    });
    assert_eq!(toasts(cx), 1);
    switch_to(&running.home, &running.guest_org(cx), cx);
    assert_eq!(toasts(cx), 0);
    let home_org = org("home", "Contoso", false);
    switch_to(&running.guest, &home_org, cx);
    assert_eq!(notice(&running.home, cx).as_deref(), Some("Draft"));
    assert_eq!(toasts(cx), 1);
}

/// Without this each window takes the notice of the other one for its own old one, without an end.
#[gpui_kit::test]
fn two_windows_keep_the_notices_of_their_own_orgs(cx: &mut TestAppContext) {
    let raise = |org: &Entity<AppState>, text: &str, cx: &mut TestAppContext| {
        org.update(cx, |state, cx| {
            let open = NoticeAction::new("Open", |_, _| {});
            state.raise_lasting_notice(Duration::from_secs(120), text.into(), open, cx);
        });
        cx.run_until_parked();
    };
    let first = running_app(cx);
    raise(&first.home, "First", cx);
    let second = running_app(cx);
    raise(&second.home, "Second", cx);
    assert_eq!(toasts(cx), 1);
    assert_eq!(notice(&first.home, cx).as_deref(), Some("First"));
    assert_eq!(notice(&second.home, cx).as_deref(), Some("Second"));
}

/// Every org has its own notes chat under one id.
#[gpui_kit::test]
fn a_chat_both_orgs_have_opens_in_the_shown_one(cx: &mut TestAppContext) {
    let running = running_app(cx);
    running.guest.update(cx, |state, _| {
        let mut notes = state.sidebar.chats[0].clone();
        notes.id = NOTES.to_owned();
        state.sidebar.chats.push(notes);
    });
    forward(&running, conversation(GUEST_CHAT), cx);
    forward(&running, conversation(NOTES), cx);
    let shown = running.orgs.read_with(cx, |orgs, _| orgs.shown().clone());
    assert!(shown == running.guest);
    assert_eq!(shown_conversation(&running, cx).as_deref(), Some(NOTES));
}

#[gpui_kit::test]
fn a_forwarded_chat_leaves_the_page_that_covers_it(cx: &mut TestAppContext) {
    let running = running_app(cx);
    // The chat behind the page is the one asked for, then another one.
    for id in [OPEN_CHAT, NOTES] {
        for page in [SidebarTab::Calendar, SidebarTab::Calls] {
            running.home.update(cx, |state, cx| {
                state.select(Selection::Chat(OPEN_CHAT.into()), cx)
            });
            cx.run_until_parked();
            with_main_root(cx, |root, cx| {
                let sidebar = root.shown.read(cx).sidebar().clone();
                sidebar.update(cx, |sidebar, cx| match page {
                    SidebarTab::Calendar => sidebar.show_calendar(cx),
                    _ => sidebar.show_calls(cx),
                });
            });
            cx.run_until_parked();
            assert!(shown_tab(cx) == page);
            forward(&running, conversation(id), cx);
            assert_eq!(shown_conversation(&running, cx).as_deref(), Some(id));
            assert!(shown_tab(cx) == SidebarTab::Chats, "{id} stays covered");
        }
    }
}

#[gpui_kit::test]
fn a_cached_chat_missing_from_the_list_opens(cx: &mut TestAppContext) {
    let running = running_app(cx);
    running.home.update(cx, |state, _| {
        state.sidebar.chats.retain(|chat| chat.id != NOTES);
    });
    forward(&running, conversation(NOTES), cx);
    assert_eq!(shown_conversation(&running, cx).as_deref(), Some(NOTES));
}

#[gpui_kit::test]
fn a_chat_that_is_not_synced_yet_opens_when_it_arrives(cx: &mut TestAppContext) {
    let running = running_app(cx);
    forward(&running, conversation(NEW_CHAT), cx);
    assert_eq!(shown_conversation(&running, cx).as_deref(), Some(OPEN_CHAT));
    sync_new_chat(&running.home, cx);
    assert_eq!(shown_conversation(&running, cx).as_deref(), Some(NEW_CHAT));
    cx.executor().advance_clock(LINK_WAIT);
    cx.run_until_parked();
    assert_eq!(notice(&running.home, cx), None);
}

#[gpui_kit::test]
fn a_chat_that_never_arrives_says_so_and_no_longer_opens(cx: &mut TestAppContext) {
    let running = running_app(cx);
    for target in [conversation(NEW_CHAT), OpenTarget::Chat(9999)] {
        forward(&running, target, cx);
        cx.executor()
            .advance_clock(LINK_WAIT + Duration::from_secs(1));
        cx.run_until_parked();
        assert_eq!(
            notice(&running.home, cx),
            Some(crate::i18n::tr(
                "conversation.notice.chat_or_channel_not_found"
            ))
        );
    }
    sync_new_chat(&running.home, cx);
    assert_eq!(shown_conversation(&running, cx).as_deref(), Some(OPEN_CHAT));
}

/// Forwards a chat that is not synced yet, runs `meanwhile`, then lets the chat arrive.
fn arrives_after(
    running: &Running,
    id: &str,
    cx: &mut TestAppContext,
    meanwhile: impl FnOnce(&Running, &mut TestAppContext),
) {
    forward(running, conversation(id), cx);
    meanwhile(running, cx);
    cx.run_until_parked();
    sync_chat(&running.home, id, cx);
}

fn select(state: &Entity<AppState>, id: &str, cx: &mut TestAppContext) {
    state.update(cx, |state, cx| state.select(Selection::Chat(id.into()), cx));
    cx.run_until_parked();
}

fn show_calendar(cx: &mut TestAppContext) {
    show_page(SidebarTab::Calendar, cx);
}

fn show_page(page: SidebarTab, cx: &mut TestAppContext) {
    with_main_root(cx, |root, cx| {
        let sidebar = root.shown.read(cx).sidebar().clone();
        sidebar.update(cx, |sidebar, cx| sidebar.open_tab(page, cx));
    });
    cx.run_until_parked();
}

#[gpui_kit::test]
fn a_late_chat_leaves_what_the_user_opened_since(cx: &mut TestAppContext) {
    let running = running_app(cx);
    let home = running.home.clone();

    arrives_after(&running, "19:late-1@thread.v2", cx, |running, cx| {
        select(&running.home, NOTES, cx)
    });
    assert_eq!(shown_conversation(&running, cx).as_deref(), Some(NOTES));

    arrives_after(&running, "19:late-2@thread.v2", cx, |_, cx| {
        show_calendar(cx)
    });
    assert_eq!(shown_conversation(&running, cx).as_deref(), Some(NOTES));
    assert!(shown_tab(cx) == SidebarTab::Calendar);

    home.update(cx, |state, cx| {
        state.show_conversation(Selection::Chat(OPEN_CHAT.into()), cx)
    });
    cx.run_until_parked();
    arrives_after(&running, "19:late-3@thread.v2", cx, |running, cx| {
        running
            .home
            .update(cx, |state, cx| state.start_new_chat(cx))
    });
    assert!(home.read_with(cx, |state, _| state.new_chat));

    select(&home, OPEN_CHAT, cx);
    arrives_after(&running, "19:late-4@thread.v2", cx, |running, cx| {
        running
            .home
            .update(cx, |state, cx| state.start_meet_now(cx))
    });
    assert!(home.read_with(cx, |state, _| state.prejoin.is_some()));
    assert_eq!(shown_conversation(&running, cx).as_deref(), Some(OPEN_CHAT));

    cx.executor()
        .advance_clock(LINK_WAIT + Duration::from_secs(1));
    cx.run_until_parked();
    assert_eq!(notice(&home, cx), None, "a chat that arrived was found");
}

#[gpui_kit::test]
fn a_late_chat_stays_away_after_a_detour(cx: &mut TestAppContext) {
    let running = running_app(cx);
    arrives_after(&running, "19:late-1@thread.v2", cx, |running, cx| {
        select(&running.home, NOTES, cx);
        select(&running.home, OPEN_CHAT, cx);
    });
    assert_eq!(shown_conversation(&running, cx).as_deref(), Some(OPEN_CHAT));
    arrives_after(&running, "19:late-2@thread.v2", cx, |running, cx| {
        show_calendar(cx);
        select(&running.home, OPEN_CHAT, cx);
    });
    assert_eq!(shown_conversation(&running, cx).as_deref(), Some(OPEN_CHAT));
}

/// The selection event of a click just before the command still waits in the queue.
#[gpui_kit::test]
fn a_chat_opened_just_before_the_command_does_not_stop_it(cx: &mut TestAppContext) {
    let running = running_app(cx);
    let command = RemoteCommand::Open(conversation(NEW_CHAT)).encode();
    running.home.update(cx, |state, cx| {
        state.select(Selection::Chat(NOTES.into()), cx);
        state.run_remote_command(&command, cx);
    });
    cx.run_until_parked();
    sync_new_chat(&running.home, cx);
    assert_eq!(shown_conversation(&running, cx).as_deref(), Some(NEW_CHAT));
}

#[gpui_kit::test]
fn a_link_that_still_waits_does_not_replace_a_newer_chat(cx: &mut TestAppContext) {
    let running = running_app(cx);
    running.home.update(cx, |state, cx| {
        // A link waits only until the first sync.
        state.last_sync = None;
        state.open_message_link("msteams:/l/message/19%3Anew%40thread.v2/1791368000000", cx);
        assert!(state.pending_link.is_some());
    });
    cx.run_until_parked();
    forward(&running, conversation(NOTES), cx);
    sync_new_chat(&running.home, cx);
    assert_eq!(shown_conversation(&running, cx).as_deref(), Some(NOTES));
}

#[gpui_kit::test]
fn a_later_command_replaces_one_that_waits(cx: &mut TestAppContext) {
    let running = running_app(cx);
    // Asked from the chat that is open, so only the replacing keeps the first one away.
    for (later, first) in [
        (conversation(OPEN_CHAT), "19:first-1@thread.v2"),
        (conversation(NEW_CHAT), "19:first-2@thread.v2"),
    ] {
        forward(&running, conversation(first), cx);
        forward(&running, later, cx);
        sync_chat(&running.home, first, cx);
        assert_eq!(shown_conversation(&running, cx).as_deref(), Some(OPEN_CHAT));
    }
    sync_new_chat(&running.home, cx);
    assert_eq!(shown_conversation(&running, cx).as_deref(), Some(NEW_CHAT));
}

/// Two launches can reach the running app in the same tick.
#[gpui_kit::test]
fn of_a_chat_and_a_link_at_once_the_later_one_is_shown(cx: &mut TestAppContext) {
    let running = running_app(cx);
    sync_new_chat(&running.home, cx);
    let link = format!("msteams:/l/message/{NEW_CHAT}/1?context=%7B%7D");
    let link = RemoteCommand::OpenLink(link).encode();
    let chat = RemoteCommand::Open(conversation(NOTES)).encode();
    for (commands, shown) in [([&chat, &link], NEW_CHAT), ([&link, &chat], NOTES)] {
        let commands = commands.map(String::clone).to_vec();
        cx.update(|cx| {
            let center = notification_center(cx).expect("the shell has one");
            center.update(cx, |center, cx| center.run_commands(commands, cx));
        });
        cx.run_until_parked();
        assert_eq!(shown_conversation(&running, cx).as_deref(), Some(shown));
    }
}

#[gpui_kit::test]
fn a_late_chat_does_not_open_unseen_in_an_org_the_user_left(cx: &mut TestAppContext) {
    let running = running_app(cx);
    arrives_after(&running, NEW_CHAT, cx, |running, cx| {
        forward(running, conversation(GUEST_CHAT), cx)
    });
    assert_eq!(
        shown_conversation(&running, cx).as_deref(),
        Some(GUEST_CHAT)
    );
    let behind = running
        .home
        .read_with(cx, |state, _| state.selection.clone());
    assert_eq!(behind, Some(Selection::Chat(OPEN_CHAT.into())));
}

/// The chat of the command line that started the app waits as long as it takes.
#[gpui_kit::test]
fn a_chat_of_the_start_still_opens_late(cx: &mut TestAppContext) {
    let running = running_app(cx);
    with_main_root(cx, |root, cx| {
        root.shown
            .update(cx, |shell, cx| shell.open_later(conversation(NEW_CHAT), cx));
    });
    select(&running.home, NOTES, cx);
    cx.executor()
        .advance_clock(LINK_WAIT + Duration::from_secs(1));
    cx.run_until_parked();
    assert_eq!(notice(&running.home, cx), None);
    sync_new_chat(&running.home, cx);
    assert_eq!(shown_conversation(&running, cx).as_deref(), Some(NEW_CHAT));
}

/// On Linux and macOS a window in the tray is closed: the command arrives with the request to
/// open a new one.
#[cfg(any(target_os = "linux", target_os = "macos"))]
#[gpui_kit::test]
fn a_window_in_the_tray_comes_back_with_the_chat(cx: &mut TestAppContext) {
    let running = running_app(cx);
    for id in [GUEST_CHAT, CHANNEL, NOTES] {
        cx.update(main_window::hide);
        cx.run_until_parked();
        assert!(cx.update(|cx| main_window::is_hidden(cx)));
        cx.update(|cx| {
            main_window::show(cx);
            let command = RemoteCommand::Open(conversation(id)).encode();
            running
                .home
                .update(cx, |state, cx| state.run_remote_command(&command, cx));
        });
        cx.run_until_parked();
        assert!(!cx.update(|cx| main_window::is_hidden(cx)));
        assert_eq!(shown_conversation(&running, cx).as_deref(), Some(id));
        let drawn = with_main_root(cx, |root, cx| {
            let mut shells = root.shells.iter();
            let shown = shells.find(|(_, shell)| *shell == root.shown);
            shown.and_then(|(state, _)| state.read(cx).selection.clone())
        });
        assert_eq!(
            drawn.as_ref().map(Selection::conversation_id),
            Some(id),
            "the window shows another org"
        );
    }
}

const WAYS_TO_ASK: [&str; 8] = [
    "call row",
    "meeting chat",
    "link",
    "message link",
    "message",
    "notification without a message",
    "pop-out",
    "pop-out of a thread",
];

/// Asks for `id` the way a click in the app does.
fn ask_for(way: &str, id: &str, app: &Entity<AppState>, cx: &mut TestAppContext) {
    let encoded = id.replace(':', "%3A").replace('@', "%40");
    cx.update(|cx| match way {
        "call row" => app.update(cx, |state, cx| {
            let row = CallRow {
                key: "row".into(),
                title: String::new(),
                subline: String::new(),
                time_label: String::new(),
                when_label: String::new(),
                missed: false,
                meeting: true,
                user_id: None,
                thread_id: Some(id.to_owned()),
            };
            state.open_chat_of_call_row(&row, cx)
        }),
        "meeting chat" => app.update(cx, |state, cx| state.open_meeting_chat(Some(id), cx)),
        "link" => open_link(&format!("msteams:/l/chat/{encoded}/conversations"), cx),
        "message link" => open_link(&format!("msteams:/l/message/{encoded}/1791368000000"), cx),
        "message" => app.update(cx, |state, cx| {
            state.jump_to_message(Selection::Chat(id.to_owned()), "m1".into(), cx)
        }),
        "notification without a message" => app.update(cx, |state, cx| {
            state.open_message(Selection::Chat(id.to_owned()), String::new(), cx)
        }),
        "pop-out" => pop_out_and_back(id, None, app, cx),
        _ => pop_out_and_back(id, Some("m1".to_owned()), app, cx),
    });
    cx.run_until_parked();
}

/// Opens the chat in a window of its own, then puts it back into the main window.
fn pop_out_and_back(
    id: &str,
    thread_root: Option<String>,
    app: &Entity<AppState>,
    cx: &mut gpui_kit::App,
) {
    let target = PopOutTarget {
        conversation_id: id.to_owned(),
        thread_root: thread_root.clone(),
    };
    let before = cx.windows();
    pop_out(app, &target, cx);
    let (app, selection) = (app.clone(), Selection::Chat(id.to_owned()));
    cx.defer(move |cx| {
        let mut windows = cx.windows().into_iter();
        let popped = windows.find(|window| !before.contains(window)).unwrap();
        popped
            .update(cx, |_, window, cx| {
                return_to_main_window(&app, selection, thread_root, window, cx)
            })
            .unwrap();
    });
}

#[gpui_kit::test]
fn a_conversation_the_user_asks_for_is_never_left_behind_a_page(cx: &mut TestAppContext) {
    let running = running_app(cx);
    sync_new_chat(&running.home, cx);
    for way in WAYS_TO_ASK {
        for page in [SidebarTab::Calendar, SidebarTab::Calls] {
            for selected_before in [OPEN_CHAT, NEW_CHAT] {
                select(&running.home, selected_before, cx);
                show_page(page, cx);
                assert!(shown_tab(cx) == page);
                ask_for(way, NEW_CHAT, &running.home, cx);
                let case = format!("{way} on {page:?} after {selected_before}");
                assert_eq!(
                    shown_conversation(&running, cx).as_deref(),
                    Some(NEW_CHAT),
                    "{case}"
                );
                assert!(shown_tab(cx) == SidebarTab::Chats, "{case} stays covered");
            }
        }
    }
}

#[gpui_kit::test]
fn a_conversation_the_user_asks_for_replaces_a_new_chat(cx: &mut TestAppContext) {
    let running = running_app(cx);
    sync_new_chat(&running.home, cx);
    for way in WAYS_TO_ASK {
        for selected_before in [OPEN_CHAT, NEW_CHAT] {
            for page in [None, Some(SidebarTab::Calls)] {
                select(&running.home, selected_before, cx);
                running
                    .home
                    .update(cx, |state, cx| state.start_new_chat(cx));
                cx.run_until_parked();
                if let Some(page) = page {
                    show_page(page, cx);
                }
                ask_for(way, NEW_CHAT, &running.home, cx);
                let case = format!("{way} on {page:?} after {selected_before}");
                let drafting = running.home.read_with(cx, |state, _| state.new_chat);
                assert!(!drafting, "{case} stays behind the new chat");
                assert_eq!(
                    shown_conversation(&running, cx).as_deref(),
                    Some(NEW_CHAT),
                    "{case}"
                );
                assert!(shown_tab(cx) == SidebarTab::Chats, "{case} stays covered");
            }
        }
    }
}

/// A "chat with" link opens the chat with that person, or a new one with several.
#[gpui_kit::test]
fn a_link_to_people_is_never_left_behind_a_page(cx: &mut TestAppContext) {
    let running = running_app(cx);
    let one = "msteams:/l/chat/0/0?users=mara.lindqvist@example.com";
    let several = format!("{one},jonas.ortega@example.com");
    for page in [SidebarTab::Calendar, SidebarTab::Calls] {
        for selected_before in [OPEN_CHAT, CHAT_WITH_MARA] {
            select(&running.home, selected_before, cx);
            show_page(page, cx);
            cx.update(|cx| open_link(one, cx));
            cx.run_until_parked();
            let case = format!("{page:?} after {selected_before}");
            assert_eq!(
                shown_conversation(&running, cx).as_deref(),
                Some(CHAT_WITH_MARA),
                "{case}"
            );
            assert!(shown_tab(cx) == SidebarTab::Chats, "{case}");
        }
        show_page(page, cx);
        cx.update(|cx| open_link(&several, cx));
        cx.run_until_parked();
        assert!(running.home.read_with(cx, |state, _| state.new_chat));
        assert!(shown_tab(cx) == SidebarTab::Chats, "{page:?}");
    }
}

/// "Add people" in a chat window of its own drafts the group in the main window.
#[cfg(any(target_os = "linux", target_os = "macos"))]
#[gpui_kit::test]
fn a_group_started_from_a_chat_window_shows_the_main_window(cx: &mut TestAppContext) {
    let running = running_app(cx);
    cx.update(main_window::hide);
    cx.run_until_parked();
    let people = ["Ada", "Ben"].map(|name| store::MemberRecord {
        user_id: Some(name.to_lowercase()),
        display_name: name.to_owned(),
    });
    running.home.update(cx, |state, cx| {
        state.start_group_chat_with(people.to_vec(), cx)
    });
    cx.run_until_parked();
    assert!(!cx.update(|cx| main_window::is_hidden(cx)));
    let drafted = with_main_root(cx, |root, cx| {
        let conversation = root.shown.read(cx).conversation().read(cx);
        conversation.drafted_people(cx)
    });
    assert_eq!(drafted.unwrap(), ["Ada", "Ben"]);
    assert!(shown_tab(cx) == SidebarTab::Chats);
}

#[gpui_kit::test]
fn a_new_chat_is_never_left_behind_a_page(cx: &mut TestAppContext) {
    let running = running_app(cx);
    for page in [SidebarTab::Calendar, SidebarTab::Calls] {
        // Nothing is selected after a start on such a page.
        for selected in [Some(Selection::Chat(OPEN_CHAT.into())), None] {
            show_page(page, cx);
            running.home.update(cx, |state, cx| {
                state.selection = selected.clone();
                state.start_new_chat(cx)
            });
            cx.run_until_parked();
            let case = format!("{page:?} with {selected:?}");
            assert!(shown_tab(cx) == SidebarTab::Chats, "{case}");
            assert!(
                running.home.read_with(cx, |state, _| state.new_chat),
                "{case}"
            );
        }
    }
}

/// A chat window keeps its org when the main window switches to another one.
#[gpui_kit::test]
fn a_chat_window_of_another_org_shows_its_org(cx: &mut TestAppContext) {
    let running = running_app(cx);
    let shown = |running: &Running, cx: &TestAppContext| {
        running.orgs.read_with(cx, |orgs, _| orgs.shown().clone())
    };
    ask_for("pop-out", GUEST_CHAT, &running.guest, cx);
    assert!(shown(&running, cx) == running.guest);
    assert_eq!(
        shown_conversation(&running, cx).as_deref(),
        Some(GUEST_CHAT)
    );

    running
        .home
        .update(cx, |state, cx| state.start_group_chat_with(Vec::new(), cx));
    cx.run_until_parked();
    assert!(shown(&running, cx) == running.home);
    assert!(running.home.read_with(cx, |state, _| state.new_chat));
}

/// The text of a chat window is not lost with it, and not missing in the main window.
#[gpui_kit::test]
fn text_typed_in_a_chat_window_is_in_the_main_window_too(cx: &mut TestAppContext) {
    let running = running_app(cx);
    let main = cx.update(|cx| main_window::current(cx).unwrap());
    let (popped, conversation) = pop_out_chat(&running.home, OPEN_CHAT, cx);
    let typed = |text: &str, cx: &mut TestAppContext| {
        popped
            .update(cx, |_, window, cx| {
                window.activate_window();
                let composer = conversation.read(cx).composer().clone();
                composer.update(cx, |composer, cx| composer.focus(window, cx));
            })
            .unwrap();
        cx.run_until_parked();
        VisualTestContext::from_window(popped, cx).simulate_input(text);
    };
    let in_main = |cx: &mut TestAppContext| {
        main.update(cx, |_, window, _| window.activate_window())
            .unwrap();
        cx.run_until_parked();
        with_main_root(cx, |root, cx| {
            let conversation = root.shown.read(cx).conversation().clone();
            let unsent = conversation.read(cx).composer().read(cx).unsent(cx);
            unsent.map(|unsent| unsent.text().to_owned())
        })
    };

    // The clock stands still, so the save that waits for a pause in the typing never runs.
    typed("Open", cx);
    assert_eq!(in_main(cx).as_deref(), Some("Open"));
    typed(" closed", cx);
    assert!(VisualTestContext::from_window(popped, cx).simulate_close());
    popped
        .update(cx, |_, window, _| window.remove_window())
        .unwrap();
    let draft = running
        .home
        .read_with(cx, |state, _| state.store.draft(OPEN_CHAT).unwrap());
    assert_eq!(draft.unwrap().preview, "Open closed");
    assert_eq!(in_main(cx).as_deref(), Some("Open closed"));

    // A look at an unchanged draft in a window of its own leaves it as it is.
    let saved_at = |cx: &mut TestAppContext| {
        let home = &running.home;
        home.read_with(cx, |state, _| {
            state.store.draft_saved_at(OPEN_CHAT).unwrap()
        })
    };
    let before = saved_at(cx);
    let (popped, _) = pop_out_chat(&running.home, OPEN_CHAT, cx);
    std::thread::sleep(Duration::from_millis(2));
    assert!(VisualTestContext::from_window(popped, cx).simulate_close());
    assert_eq!(saved_at(cx), before);
}

/// Every org has a notes chat under the same id.
#[gpui_kit::test]
fn the_notes_of_two_orgs_get_a_window_each(cx: &mut TestAppContext) {
    let running = running_app(cx);
    let target = PopOutTarget {
        conversation_id: NOTES.to_owned(),
        thread_root: None,
    };
    let new_windows = |org: &Entity<AppState>, cx: &mut TestAppContext| {
        let before = cx.windows();
        cx.update(|cx| pop_out(org, &target, cx));
        cx.run_until_parked();
        let mut windows = cx.windows();
        windows.retain(|window| !before.contains(window));
        windows
    };
    let home = new_windows(&running.home, cx)[0];
    let guest = new_windows(&running.guest, cx);
    assert_eq!(guest.len(), 1, "not the window of the home org");
    let guest = guest[0];
    for (org, window) in [(&running.home, home), (&running.guest, guest)] {
        assert!(new_windows(org, cx).is_empty());
        let in_front = window.update(cx, |_, window, _| window.is_window_active());
        assert!(in_front.unwrap(), "its own window comes to the front");
    }
}

#[gpui_kit::test]
fn only_the_chat_window_in_front_is_the_active_one(cx: &mut TestAppContext) {
    let running = running_app(cx);
    // Nobody uses the computer that runs the test, which Windows and macOS report.
    let (_sender, active) = tokio::sync::watch::channel(true);
    cx.update(|cx| cx.set_global(UserActive(active)));
    let main = cx.update(|cx| main_window::current(cx).unwrap());
    let (home_notes, _) = pop_out_chat(&running.home, NOTES, cx);
    let (home_chat, _) = pop_out_chat(&running.home, OPEN_CHAT, cx);
    let (guest_notes, _) = pop_out_chat(&running.guest, NOTES, cx);
    // The window in front, and what each org has open in it.
    let cases = [
        (home_notes, Some(NOTES), None),
        (home_chat, Some(OPEN_CHAT), None),
        (guest_notes, None, Some(NOTES)),
        (main, None, None),
    ];
    for (window, home, guest) in cases {
        window
            .update(cx, |_, window, _| window.activate_window())
            .unwrap();
        cx.run_until_parked();
        for (org, expected) in [(&running.home, home), (&running.guest, guest)] {
            let target = cx.update(|cx| active_pop_out(org, cx));
            let shown = target.map(|target| target.conversation_id);
            assert_eq!(shown.as_deref(), expected);
        }
    }
}

const GUEST_TENANT: &str = "00000000-0000-4000-8000-00000000fab1";

/// The one window that popping out `id` opens, and its conversation.
fn pop_out_chat(
    org: &Entity<AppState>,
    id: &str,
    cx: &mut TestAppContext,
) -> (AnyWindowHandle, Entity<ConversationView>) {
    let before = cx.windows();
    let target = PopOutTarget {
        conversation_id: id.to_owned(),
        thread_root: None,
    };
    cx.update(|cx| pop_out(org, &target, cx));
    cx.run_until_parked();
    new_chat_window(&before, cx)
}

/// The one window that is not in `before`, and its conversation.
fn new_chat_window(
    before: &[AnyWindowHandle],
    cx: &mut TestAppContext,
) -> (AnyWindowHandle, Entity<ConversationView>) {
    let mut windows = cx.windows();
    windows.retain(|window| !before.contains(window));
    let [window] = windows[..] else {
        panic!("one new window, not {}", windows.len());
    };
    let conversation = window
        .update(cx, |_, window, cx| {
            let root = window.root::<Root>().flatten().expect("a mounted window");
            let view = root.read(cx).view().clone().downcast::<ChatPopOutView>();
            view.expect("a chat window").read(cx).conversation().clone()
        })
        .unwrap();
    (window, conversation)
}

/// Presses the keys of "Start a chat in a new window" in the main window.
fn start_chat_in_new_window(
    cx: &mut TestAppContext,
) -> (AnyWindowHandle, Entity<ConversationView>) {
    let label = "Start a chat in a new window";
    let shortcut = SHORTCUTS.iter().find(|shortcut| shortcut.label == label);
    let main = cx.update(|cx| {
        bind_keys(cx);
        main_window::current(cx).unwrap()
    });
    let before = cx.windows();
    let mut main = VisualTestContext::from_window(main, cx);
    main.simulate_keystrokes(shortcut.unwrap().keys_for_platform());
    cx.run_until_parked();
    new_chat_window(&before, cx)
}

#[gpui_kit::test]
fn a_chat_started_in_a_new_window_stays_there(cx: &mut TestAppContext) {
    let running = running_app(cx);
    for main_starts_one_too in [false, true] {
        select(&running.home, OPEN_CHAT, cx);
        if main_starts_one_too {
            (running.home).update(cx, |state, cx| state.start_new_chat(cx));
            cx.run_until_parked();
        }
        let main_is_untouched = |cx: &TestAppContext| {
            let new_chat = running.home.read_with(cx, |state, _| state.new_chat);
            assert_eq!(shown_conversation(&running, cx).as_deref(), Some(OPEN_CHAT));
            assert_eq!(new_chat, main_starts_one_too);
        };
        let (window, conversation) = start_chat_in_new_window(cx);
        let shown = |cx: &TestAppContext| {
            conversation.read_with(cx, |view, cx| {
                (view.drafted_people(cx), view.shown_conversation())
            })
        };
        assert_eq!(shown(cx), (Some(vec![]), None));

        let mut visual = VisualTestContext::from_window(window, cx);
        visual.simulate_keystrokes("escape escape");
        main_is_untouched(cx);
        visual.simulate_input("lea");
        visual.simulate_keystrokes("enter enter");
        visual.simulate_input("Hello Lea");
        visual.simulate_keystrokes("enter");
        cx.run_until_parked();
        main_is_untouched(cx);
        let (people, chat) = shown(cx);
        assert_eq!(people, None, "it is no longer a new chat");
        let chat = chat.expect("the chat with Lea");
        let store = running.home.read_with(cx, |state, _| state.store.clone());
        let preview = store.chat(&chat).unwrap().unwrap().last_message_preview;
        assert_eq!(preview.as_deref(), Some("Hello Lea"));

        let windows = cx.windows().len();
        let target = PopOutTarget {
            conversation_id: chat,
            thread_root: None,
        };
        cx.update(|cx| pop_out(&running.home, &target, cx));
        cx.run_until_parked();
        assert_eq!(cx.windows().len(), windows, "the chat has its window");
        assert!(VisualTestContext::from_window(window, cx).simulate_close());
        window
            .update(cx, |_, window, _| window.remove_window())
            .ok();
        cx.run_until_parked();
    }
}

/// Otherwise the chat in front would still notify.
#[gpui_kit::test]
fn a_new_chat_window_counts_as_in_front_when_its_chat_has_another(cx: &mut TestAppContext) {
    let running = running_app(cx);
    let (_sender, active) = tokio::sync::watch::channel(true);
    cx.update(|cx| cx.set_global(UserActive(active)));
    pop_out_chat(&running.home, CHAT_WITH_MARA, cx);
    let (window, conversation) = start_chat_in_new_window(cx);
    let mut visual = VisualTestContext::from_window(window, cx);
    visual.simulate_input("mara");
    visual.simulate_keystrokes("enter enter");
    visual.simulate_input("Hello Mara");
    visual.simulate_keystrokes("enter");
    window
        .update(cx, |_, window, _| window.activate_window())
        .unwrap();
    cx.run_until_parked();
    let drafted = conversation.read_with(cx, |view, cx| view.drafted_people(cx));
    assert_eq!(drafted, None, "sent");
    let target = cx.update(|cx| active_pop_out(&running.home, cx));
    let shown = target.map(|target| target.conversation_id);
    assert_eq!(shown.as_deref(), Some(CHAT_WITH_MARA));
}

#[gpui_kit::test]
fn a_new_chat_window_closes_with_its_org_unless_it_holds_text(cx: &mut TestAppContext) {
    let running = running_app(cx);
    let open = |text: &str, cx: &mut TestAppContext| {
        let before = cx.windows();
        cx.update(|cx| pop_out_new_chat(&running.guest, cx));
        cx.run_until_parked();
        let (window, conversation) = new_chat_window(&before, cx);
        window
            .update(cx, |_, window, cx| {
                conversation.update(cx, |view, cx| view.set_composer_text(text, window, cx))
            })
            .unwrap();
        window
    };
    let empty = open("", cx);
    let typed = open("not sent yet", cx);
    running.home.update(cx, |_, cx| {
        cx.emit(AppEvent::Org(OrgRequest::Refused(GUEST_TENANT.to_owned())))
    });
    cx.run_until_parked();
    let windows = cx.windows();
    assert!(!windows.contains(&empty));
    assert!(windows.contains(&typed), "no draft holds the text");

    let mut typed = VisualTestContext::from_window(typed, cx);
    assert!(!typed.simulate_close(), "it says so first");
    assert!(typed.simulate_close());
}

#[gpui_kit::test]
fn the_chat_windows_of_an_org_close_with_it(cx: &mut TestAppContext) {
    for request in [OrgRequest::Refused, OrgRequest::Gone] {
        let running = running_app(cx);
        let main = cx.update(|cx| main_window::current(cx).unwrap());
        let (home, _) = pop_out_chat(&running.home, OPEN_CHAT, cx);
        let (guest, conversation) = pop_out_chat(&running.guest, GUEST_CHAT, cx);
        let store = running.guest.read_with(cx, |state, _| state.store.clone());
        guest
            .update(cx, |_, window, cx| {
                conversation.update(cx, |conversation, cx| {
                    conversation.set_composer_text("not sent yet", window, cx)
                });
            })
            .unwrap();

        running.home.update(cx, |_, cx| {
            cx.emit(AppEvent::Org(request(GUEST_TENANT.to_owned())))
        });
        cx.run_until_parked();

        let windows = cx.windows();
        assert!(!windows.contains(&guest));
        assert!(windows.contains(&home) && windows.contains(&main));
        let draft = store.draft(GUEST_CHAT).unwrap().expect("a stored draft");
        assert_eq!(draft.preview, "not sent yet");
    }
}

#[gpui_kit::test]
fn a_chat_window_with_a_file_outlives_its_org(cx: &mut TestAppContext) {
    let running = running_app(cx);
    let (guest, conversation) = pop_out_chat(&running.guest, GUEST_CHAT, cx);
    let file = vec![concat!(env!("CARGO_MANIFEST_DIR"), "/Cargo.toml").into()];
    guest
        .update(cx, |_, window, cx| {
            let composer = conversation.read(cx).composer().clone();
            composer.update(cx, |composer, cx| composer.add_paths(file, window, cx));
        })
        .unwrap();

    running.home.update(cx, |_, cx| {
        cx.emit(AppEvent::Org(OrgRequest::Refused(GUEST_TENANT.to_owned())))
    });
    cx.run_until_parked();

    assert!(cx.windows().contains(&guest), "no draft holds the file");
}

/// The button in the header of a chat window.
#[gpui_kit::test]
fn a_chat_goes_back_to_the_main_window_without_losing_a_file(cx: &mut TestAppContext) {
    let running = running_app(cx);
    let main = cx.update(|cx| main_window::current(cx).unwrap());
    for with_file in [true, false] {
        select(&running.home, NOTES, cx);
        let (popped, conversation) = pop_out_chat(&running.home, OPEN_CHAT, cx);
        popped
            .update(cx, |_, window, cx| {
                let composer = conversation.read(cx).composer().clone();
                composer.update(cx, |composer, cx| {
                    composer.focus(window, cx);
                    if with_file {
                        let file = concat!(env!("CARGO_MANIFEST_DIR"), "/Cargo.toml").into();
                        composer.add_paths(vec![file], window, cx);
                    }
                });
            })
            .unwrap();
        VisualTestContext::from_window(popped, cx).simulate_input("plan");
        popped
            .update(cx, |_, window, cx| {
                conversation.update(cx, |conversation, cx| {
                    conversation.return_to_main_window(window, cx)
                })
            })
            .unwrap();
        cx.run_until_parked();

        let shown = if with_file { NOTES } else { OPEN_CHAT };
        assert_eq!(cx.windows().contains(&popped), with_file);
        assert_eq!(shown_conversation(&running, cx).as_deref(), Some(shown));
        let in_front = main.update(cx, |_, window, _| window.is_window_active());
        assert_eq!(in_front.unwrap(), !with_file);
        let store = running.home.read_with(cx, |state, _| state.store.clone());
        assert_eq!(store.draft(OPEN_CHAT).unwrap().unwrap().preview, "plan");
        if with_file {
            let file_stays = conversation.read_with(cx, |conversation, cx| {
                conversation.composer().read(cx).has_unstored_content(cx)
            });
            assert!(file_stays);
            assert!(conversation.read_with(cx, |conversation, _| conversation.says_not_sent()));
            popped
                .update(cx, |_, window, cx| {
                    let composer = conversation.read(cx).composer().clone();
                    composer.update(cx, |composer, cx| {
                        let mut without_file = composer.unsent(cx).unwrap();
                        without_file.files.clear();
                        composer.restore(&without_file, window, cx)
                    });
                })
                .unwrap();
            cx.run_until_parked();
            let said = conversation.read_with(cx, |conversation, _| conversation.says_not_sent());
            assert!(!said, "nothing keeps the window any more");
            store.delete_draft(OPEN_CHAT).unwrap();
            popped
                .update(cx, |_, window, _| window.remove_window())
                .unwrap();
        }
    }
}

#[gpui_kit::test]
fn a_chat_window_with_a_file_closes_only_when_asked_again(cx: &mut TestAppContext) {
    let running = running_app(cx);
    for with_file in [false, true] {
        let (popped, conversation) = pop_out_chat(&running.home, OPEN_CHAT, cx);
        popped
            .update(cx, |_, window, cx| {
                let composer = conversation.read(cx).composer().clone();
                composer.update(cx, |composer, cx| {
                    composer.focus(window, cx);
                    if with_file {
                        let file = concat!(env!("CARGO_MANIFEST_DIR"), "/Cargo.toml").into();
                        composer.add_paths(vec![file], window, cx);
                    }
                });
            })
            .unwrap();
        let mut window = VisualTestContext::from_window(popped, cx);
        window.simulate_input("plan");
        if with_file {
            assert!(!window.simulate_close());
            window.run_until_parked();
            assert!(conversation.read_with(&window, |view, _| view.says_not_sent()));
            // Without the file nothing is left to discard: a new one is asked about again.
            let composer = conversation.read_with(&window, |view, _| view.composer().clone());
            composer.update_in(&mut window, |composer, window, cx| {
                let mut without_file = composer.unsent(cx).unwrap();
                without_file.files.clear();
                composer.restore(&without_file, window, cx);
            });
            window.run_until_parked();
            assert!(!conversation.read_with(&window, |view, _| view.says_not_sent()));
            composer.update_in(&mut window, |composer, window, cx| {
                let file = concat!(env!("CARGO_MANIFEST_DIR"), "/Cargo.toml").into();
                composer.add_paths(vec![file], window, cx);
            });
            window.run_until_parked();
            assert!(!window.simulate_close());
        }
        assert!(window.simulate_close());
        let store = running.home.read_with(cx, |state, _| state.store.clone());
        assert_eq!(store.draft(OPEN_CHAT).unwrap().unwrap().preview, "plan");
        store.delete_draft(OPEN_CHAT).unwrap();
        popped
            .update(cx, |_, window, _| window.remove_window())
            .unwrap();
        cx.run_until_parked();
    }
}

#[gpui_kit::test]
fn a_link_clicked_in_a_chat_window_brings_the_main_window_to_the_front(cx: &mut TestAppContext) {
    let running = running_app(cx);
    sync_new_chat(&running.home, cx);
    let main = cx.update(|cx| main_window::current(cx).unwrap());
    let target = PopOutTarget {
        conversation_id: OPEN_CHAT.to_owned(),
        thread_root: None,
    };
    cx.update(|cx| pop_out(&running.home, &target, cx));
    cx.run_until_parked();
    let windows = cx.windows();
    let popped = *windows.iter().find(|window| **window != main).unwrap();
    for way in ["link", "message link"] {
        popped
            .update(cx, |_, window, _| window.activate_window())
            .unwrap();
        cx.run_until_parked();
        let main_active = |cx: &mut TestAppContext| {
            main.update(cx, |_, window, _| window.is_window_active())
                .unwrap()
        };
        assert!(!main_active(cx));
        ask_for(way, NEW_CHAT, &running.home, cx);
        assert!(main_active(cx), "{way}");
        assert_eq!(
            shown_conversation(&running, cx).as_deref(),
            Some(NEW_CHAT),
            "{way}"
        );
        select(&running.home, OPEN_CHAT, cx);
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[gpui_kit::test]
fn a_conversation_the_user_asks_for_brings_the_main_window_back_from_the_tray(
    cx: &mut TestAppContext,
) {
    let running = running_app(cx);
    sync_new_chat(&running.home, cx);
    for way in WAYS_TO_ASK {
        select(&running.home, OPEN_CHAT, cx);
        cx.update(main_window::hide);
        cx.run_until_parked();
        assert!(cx.update(|cx| main_window::is_hidden(cx)), "{way}");
        ask_for(way, NEW_CHAT, &running.home, cx);
        assert!(!cx.update(|cx| main_window::is_hidden(cx)), "{way}");
        assert_eq!(
            shown_conversation(&running, cx).as_deref(),
            Some(NEW_CHAT),
            "{way}"
        );
        assert!(shown_tab(cx) == SidebarTab::Chats, "{way}");
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[gpui_kit::test]
fn the_tray_menu_opens_settings_in_a_window_closed_into_the_tray(cx: &mut TestAppContext) {
    running_app(cx);
    let center = cx.update(|cx| notification_center(cx).unwrap());
    cx.update(main_window::hide);
    cx.run_until_parked();
    assert!(cx.update(|cx| main_window::is_hidden(cx)));

    center.update(cx, |center, cx| {
        center.show_settings(SettingsSection::Notifications, cx)
    });
    cx.run_until_parked();

    assert!(!cx.update(|cx| main_window::is_hidden(cx)));
    assert!(with_main_root(cx, |root, cx| root
        .shown
        .read(cx)
        .settings_open()));
}

#[gpui_kit::test]
fn a_chat_removed_behind_a_page_leaves_the_page_open(cx: &mut TestAppContext) {
    let running = running_app(cx);
    for page in [SidebarTab::Calendar, SidebarTab::Calls] {
        select(&running.home, OPEN_CHAT, cx);
        show_page(page, cx);
        // What the app does when the open chat was left on another device.
        select(&running.home, NOTES, cx);
        assert!(shown_tab(cx) == page);
    }
}

/// A click on a notification or a due reminder of another org.
#[gpui_kit::test]
fn a_message_of_another_org_opens_at_the_message(cx: &mut TestAppContext) {
    // The engine set below answers from its own thread.
    cx.executor().allow_parking();
    let running = running_app(cx);
    let message_id = running.guest.read_with(cx, |state, _| {
        let messages = state.store.messages(GUEST_CHAT, None, 10).unwrap();
        messages[0].message_id.clone()
    });
    let guest = org("00000000-0000-4000-8000-00000000fab1", "Fabrikam", true);
    let open = |message_id: &str, cx: &mut TestAppContext| {
        let jumps = count_jumps(&running.guest, cx);
        running.home.update(cx, |state, cx| {
            state.switch_org_to_message(&guest, GUEST_CHAT.into(), message_id.into(), cx)
        });
        cx.run_until_parked();
        assert_eq!(
            shown_conversation(&running, cx).as_deref(),
            Some(GUEST_CHAT)
        );
        jumps.get()
    };
    assert_eq!(open(&message_id, cx), 1);

    // Hidden from the list, the chat still opens.
    running.guest.update(cx, |state, _| {
        state.sidebar.chats.retain(|chat| chat.id != GUEST_CHAT);
        state.selection = None;
    });
    assert_eq!(open(&message_id, cx), 1);

    // An org that is not signed in yet shows the chat, and the message once it is.
    for (meanwhile, jumped) in [
        ("waits", 1),
        ("other chat", 0),
        ("there and back", 0),
        ("new chat", 0),
        ("new chat and back", 0),
        ("home", 0),
    ] {
        running.guest.update(cx, |state, _| {
            state.mode.demo = false;
            state.engine = None;
        });
        assert_eq!(open(&message_id, cx), 0);
        let jumps = count_jumps(&running.guest, cx);
        running.guest.update(cx, |state, cx| match meanwhile {
            "other chat" | "there and back" => {
                state.select(Selection::Chat(OTHER_GUEST_CHAT.into()), cx)
            }
            "new chat" | "new chat and back" => state.start_new_chat(cx),
            "home" => state.switch_org(&org("home", "Contoso", false), cx),
            _ => {}
        });
        cx.run_until_parked();
        if matches!(meanwhile, "there and back" | "new chat and back") {
            select(&running.guest, GUEST_CHAT, cx);
        }
        running.guest.update(cx, |state, cx| {
            state.engine = Some(test_engine(state.store.clone()));
            cx.emit(AppEvent::Status);
        });
        cx.run_until_parked();
        assert_eq!(jumps.get(), jumped, "{meanwhile}");
        let shown = running.orgs.read_with(cx, |orgs, _| orgs.shown().clone());
        assert_eq!(shown == running.home, meanwhile == "home", "{meanwhile}");
    }
}

fn count_jumps(state: &Entity<AppState>, cx: &mut TestAppContext) -> Rc<Cell<usize>> {
    let jumps = Rc::new(Cell::new(0));
    let seen = jumps.clone();
    cx.update(|cx| {
        cx.subscribe(state, move |_, event: &AppEvent, _| {
            if matches!(event, AppEvent::Jump) {
                seen.set(seen.get() + 1);
            }
        })
        .detach();
    });
    jumps
}
