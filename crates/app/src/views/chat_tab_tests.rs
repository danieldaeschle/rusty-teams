use gpui_kit::{Entity, Modifiers, MouseButton, TestAppContext, VisualTestContext, px, size};
use state::app_state::{AppState, Selection};

use crate::layout_guard::frames::{collect, mount};
use app_conversation::views::chat_tab_dialog::{
    TAB_DIALOG_CONFIRM, TAB_DIALOG_LINK, TAB_DIALOG_NAME,
};
use app_ui_kit::channel_tabs::{ADD_TAB_TAG, added_tab_selector};

const CHAT: &str = "demo-chat-release";

fn click(visual: &mut VisualTestContext, tag: &'static str) {
    let bounds = visual.debug_bounds(tag).expect(tag);
    visual.simulate_click(bounds.center(), Modifiers::default());
    collect(visual, None);
}

fn type_into(visual: &mut VisualTestContext, tag: &'static str, text: &str) {
    click(visual, tag);
    visual.simulate_input(text);
    collect(visual, None);
}

fn names(visual: &mut VisualTestContext, app: &Entity<AppState>) -> Vec<String> {
    let tabs = visual.update(|_, cx| app.read(cx).chat_tabs[CHAT].clone());
    tabs.into_iter().map(|tab| tab.name).collect()
}

fn pick_in_tab_menu(visual: &mut VisualTestContext, index: usize, keys: &str) {
    let selector: &'static str = added_tab_selector(index).leak();
    let position = visual.debug_bounds(selector).expect(selector).center();
    visual.simulate_mouse_down(position, MouseButton::Right, Modifiers::default());
    visual.simulate_mouse_up(position, MouseButton::Right, Modifiers::default());
    collect(visual, None);
    visual.simulate_keystrokes(keys);
    collect(visual, None);
}

#[gpui_kit::test]
fn tabs_are_added_renamed_and_removed(cx: &mut TestAppContext) {
    let _lock = app_base::ui_locale::locale_test_lock();
    let (handle, app) = mount(cx);
    cx.update(|cx| cx.set_reduce_motion(true));
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.simulate_resize(size(px(1700.), px(800.)));
    visual.update(|_, cx| {
        app.update(cx, |state, cx| {
            state.select(Selection::Chat(CHAT.to_owned()), cx)
        })
    });
    collect(&mut visual, None);
    let before = names(&mut visual, &app);

    click(&mut visual, ADD_TAB_TAG);
    type_into(&mut visual, TAB_DIALOG_LINK, "no address");
    click(&mut visual, TAB_DIALOG_CONFIRM);
    assert_eq!(names(&mut visual, &app), before);
    visual.simulate_keystrokes("escape");
    collect(&mut visual, None);

    click(&mut visual, ADD_TAB_TAG);
    type_into(&mut visual, TAB_DIALOG_LINK, "www.example.com/budget");
    click(&mut visual, TAB_DIALOG_CONFIRM);
    let added = names(&mut visual, &app);
    assert_eq!(added.last().map(String::as_str), Some("example.com"));
    assert_eq!(added.len(), before.len() + 1);

    pick_in_tab_menu(&mut visual, 0, "down enter");
    type_into(&mut visual, TAB_DIALOG_NAME, " 2");
    click(&mut visual, TAB_DIALOG_CONFIRM);
    assert_eq!(names(&mut visual, &app)[0], format!("{} 2", before[0]));

    pick_in_tab_menu(&mut visual, 0, "up enter");
    click(&mut visual, TAB_DIALOG_CONFIRM);
    assert_eq!(names(&mut visual, &app), added[1..]);
}
