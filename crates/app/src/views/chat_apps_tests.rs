use app_people::views::chat_apps_dialog::open_chat_apps;
use gpui_kit::{Entity, Modifiers, TestAppContext, VisualTestContext, px, size};
use state::app_state::{AppState, TestAccount};

use crate::layout_guard::frames::{collect, mount};

const CHAT: &str = "demo-chat-release";
const POLLS: &str = "chat-apps/demo-app-polls";
const AGENDA: &str = "chat-apps/demo-app-agenda";
const REMOVE: &str = "chat-app-remove";

fn click(visual: &mut VisualTestContext, tag: &'static str) {
    let bounds = visual.debug_bounds(tag).expect(tag);
    visual.simulate_click(bounds.center(), Modifiers::default());
    visual.run_until_parked();
    collect(visual, None);
}

fn wait_until(visual: &mut VisualTestContext, tag: &'static str, shown: bool) {
    for _ in 0..200 {
        visual.run_until_parked();
        collect(visual, None);
        if visual.debug_bounds(tag).is_some() == shown {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    panic!("{tag}: waited in vain for {shown}");
}

fn open(cx: &mut TestAppContext) -> (VisualTestContext, Entity<AppState>) {
    cx.executor().allow_parking();
    let (handle, app) = mount(cx);
    cx.update(|cx| cx.set_reduce_motion(true));
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.simulate_resize(size(px(640.), px(480.)));
    visual.update(|window, cx| open_chat_apps(&app, CHAT, window, cx));
    wait_until(&mut visual, POLLS, true);
    (visual, app)
}

#[gpui_kit::test]
fn an_app_leaves_the_chat_only_after_a_yes(cx: &mut TestAppContext) {
    let _lock = app_base::ui_locale::locale_test_lock();
    let (mut visual, _) = open(cx);
    for tag in [POLLS, AGENDA] {
        let more = visual.debug_bounds(tag).unwrap();
        assert!(more.right() <= px(640.) && more.bottom() <= px(480.));
    }
    click(&mut visual, POLLS);
    visual.simulate_keystrokes("up");
    collect(&mut visual, None);
    visual.simulate_keystrokes("enter");
    visual.run_until_parked();
    collect(&mut visual, None);
    assert!(visual.debug_bounds(POLLS).is_some(), "asked first");
    click(&mut visual, REMOVE);
    wait_until(&mut visual, POLLS, false);
    assert!(visual.debug_bounds(AGENDA).is_some());
}

#[gpui_kit::test]
fn only_members_of_the_organization_manage_the_apps_of_a_chat(cx: &mut TestAppContext) {
    let (_, app) = mount(cx);
    cx.update(|cx| {
        app.update(cx, |state, _| {
            let notes = teams_core::NOTES_CHAT_ID;
            for (chat, may) in [
                (CHAT, true),
                ("demo-chat-mara", true),
                ("demo-chat-wiki-bot", false),
                ("demo-channel-1-1", false),
                (notes, false),
            ] {
                assert_eq!(state.can_manage_apps(chat), may, "{chat}");
            }
            for account in [TestAccount::Guest, TestAccount::Personal] {
                state.set_test_account(account);
                assert!(!state.can_manage_apps(CHAT));
            }
        })
    });
}
