use gpui_kit::{Entity, Modifiers, MouseButton, TestAppContext, VisualTestContext, px, size};
use state::app_state::{AppState, Selection};

use crate::layout_guard::frames::{collect, mount};
use app_conversation::views::chat_tab_dialog::{
    TAB_DIALOG_CONFIRM, TAB_DIALOG_LINK, TAB_DIALOG_NAME,
};
use app_ui_kit::channel_tabs::{ADD_TAB_TAG, TAB_OVERFLOW_TAG, added_tab_selector};

const CHAT: &str = "demo-chat-release";
const CHANNEL: &str = "demo-channel-1-2";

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

fn channel_names(visual: &mut VisualTestContext, app: &Entity<AppState>) -> Vec<String> {
    let tabs = visual.update(|_, cx| app.read(cx).store.channel_tabs(CHANNEL).unwrap());
    tabs.into_iter().map(|tab| tab.name).collect()
}

fn press_in_folded_tabs(visual: &mut VisualTestContext, keys: &[&str]) {
    click(visual, TAB_OVERFLOW_TAG);
    for key in keys {
        visual.simulate_keystrokes(key);
        collect(visual, None);
    }
}

#[gpui_kit::test]
fn the_tabs_of_a_channel_change_too_also_the_folded_ones(cx: &mut TestAppContext) {
    let _lock = app_base::ui_locale::locale_test_lock();
    let (handle, app) = mount(cx);
    cx.update(|cx| cx.set_reduce_motion(true));
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.simulate_resize(size(px(1300.), px(800.)));
    visual.update(|_, cx| {
        app.update(cx, |state, cx| {
            state.select(Selection::Channel(CHANNEL.to_owned()), cx)
        })
    });
    collect(&mut visual, None);
    let before = channel_names(&mut visual, &app);

    click(&mut visual, ADD_TAB_TAG);
    type_into(&mut visual, TAB_DIALOG_LINK, "www.example.com/budget");
    click(&mut visual, TAB_DIALOG_CONFIRM);
    let added = channel_names(&mut visual, &app);
    assert_eq!(added.last().map(String::as_str), Some("example.com"));
    assert_eq!(added.len(), before.len() + 1);

    let shown = (0..added.len())
        .take_while(|index| {
            visual
                .debug_bounds(added_tab_selector(*index).leak())
                .is_some()
        })
        .count();
    assert!(shown < added.len());
    press_in_folded_tabs(&mut visual, &["down", "right", "enter"]);
    type_into(&mut visual, TAB_DIALOG_NAME, " 2");
    click(&mut visual, TAB_DIALOG_CONFIRM);
    let renamed = channel_names(&mut visual, &app);
    assert_eq!(renamed[shown], format!("{} 2", added[shown]));

    press_in_folded_tabs(&mut visual, &["down", "right", "up", "enter"]);
    click(&mut visual, TAB_DIALOG_CONFIRM);
    assert_eq!(channel_names(&mut visual, &app).len(), before.len());
}

#[gpui_kit::test]
fn a_member_without_the_right_sees_no_button_for_a_new_tab(cx: &mut TestAppContext) {
    let _lock = app_base::ui_locale::locale_test_lock();
    let (handle, app) = mount(cx);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.simulate_resize(size(px(1300.), px(800.)));
    visual.update(|_, cx| {
        app.update(cx, |state, cx| {
            for team in &mut state.sidebar.teams {
                for access in team.access.values_mut() {
                    access.change_tabs = false;
                }
            }
            state.select(Selection::Channel(CHANNEL.to_owned()), cx)
        })
    });
    collect(&mut visual, None);
    assert!(visual.debug_bounds(ADD_TAB_TAG).is_none());
}
