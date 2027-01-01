use app_base::task_dialog::sdk::TabSetup;
use gpui_kit::{Entity, Modifiers, TestAppContext, VisualTestContext, px, size};
use state::app_state::{AppState, Selection, WebViewProfile};
use state::tab_apps::TabApp;

use crate::layout_guard::frames::{collect, mount};
use app_conversation::views::chat_tab_dialog::TAB_DIALOG_LINK;
use app_conversation::views::tab_app_dialog::{TAB_APP_ADD, TAB_APP_SAVE, TAB_APP_WEBSITE};
use app_ui_kit::channel_tabs::ADD_TAB_TAG;

const CHAT: &str = "demo-chat-release";

fn click(visual: &mut VisualTestContext, tag: &'static str) {
    let bounds = visual.debug_bounds(tag).expect(tag);
    visual.simulate_click(bounds.center(), Modifiers::default());
    visual.run_until_parked();
    collect(visual, None);
}

fn open_chat(cx: &mut TestAppContext) -> (VisualTestContext, Entity<AppState>) {
    cx.executor().allow_parking();
    let (handle, app) = mount(cx);
    cx.update(|cx| cx.set_reduce_motion(true));
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.simulate_resize(size(px(1700.), px(900.)));
    visual.update(|_, cx| {
        app.update(cx, |state, cx| {
            state.web_pages = Some(WebViewProfile {
                user_data_folder: Default::default(),
                os_sso: false,
            });
            state.select(Selection::Chat(CHAT.to_owned()), cx)
        })
    });
    collect(&mut visual, None);
    (visual, app)
}

fn wait_for(visual: &mut VisualTestContext, tag: &'static str) {
    for _ in 0..200 {
        visual.run_until_parked();
        collect(visual, None);
        if visual.debug_bounds(tag).is_some() {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    panic!("{tag} is not shown");
}

#[gpui_kit::test]
fn a_new_tab_is_a_website_or_an_app(cx: &mut TestAppContext) {
    let _lock = app_base::ui_locale::locale_test_lock();
    let (mut visual, _) = open_chat(cx);
    click(&mut visual, ADD_TAB_TAG);
    click(&mut visual, TAB_APP_WEBSITE);
    assert!(visual.debug_bounds(TAB_DIALOG_LINK).is_some());
}

#[gpui_kit::test]
fn an_app_that_the_chat_lacks_is_added_only_after_a_yes(cx: &mut TestAppContext) {
    let _lock = app_base::ui_locale::locale_test_lock();
    let (mut visual, _) = open_chat(cx);
    click(&mut visual, ADD_TAB_TAG);
    wait_for(&mut visual, "tab-app/demo-app-agenda");
    click(&mut visual, "tab-app/demo-app-agenda");
    assert!(visual.debug_bounds(TAB_APP_ADD).is_some());
    assert!(visual.debug_bounds(TAB_APP_SAVE).is_none());
    visual.simulate_resize(size(px(640.), px(480.)));
    click(&mut visual, TAB_APP_ADD);
    wait_for(&mut visual, TAB_APP_SAVE);
    let save = visual.debug_bounds(TAB_APP_SAVE).unwrap();
    assert!(save.bottom() <= px(480.), "{save:?}");
}

#[gpui_kit::test]
fn the_tab_of_an_app_has_the_name_its_page_gave_or_the_one_of_the_app(cx: &mut TestAppContext) {
    let (mut visual, app) = open_chat(cx);
    let found: TabApp = state::demo::tab_apps().remove(0);
    let setup = |name: Option<&str>| TabSetup {
        name: name.map(str::to_owned),
        entity_id: Some("poll-1".into()),
        content_url: "https://example.com/poll".into(),
        website_url: None,
        remove_url: None,
    };
    let names = visual.update(|_, cx| {
        app.update(cx, |state, cx| {
            for name in [Some("Lunch"), None, None] {
                state.add_app_tab(CHAT, &found, setup(name), cx);
            }
            let tabs = state.chat_tabs[CHAT].iter().rev().take(3).rev();
            tabs.map(|tab| tab.name.clone()).collect::<Vec<_>>()
        })
    });
    assert_eq!(names, ["Lunch", "Polls", "Polls (1)"]);
}
