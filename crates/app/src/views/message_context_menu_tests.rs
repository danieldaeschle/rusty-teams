use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{Bounds, MouseButton, Pixels, TestAppContext, VisualTestContext, point, px, size};

use crate::app_state::Selection;
use crate::layout_guard::frames::{collect, menu_rows, mount};
use crate::views::message_context_menu::CONTEXT_MENU_TAG;
use crate::views::message_row::BUBBLE_TAGS;

#[gpui_kit::test]
fn right_click_copies_the_selected_message_text(cx: &mut TestAppContext) {
    let (handle, app) = mount(cx);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.simulate_resize(size(px(1280.), px(800.)));
    visual.update(|_, cx| {
        app.update(cx, |state, cx| {
            state.set_actions_on_right_click(true, cx);
            state.select(Selection::Chat("demo-chat-priya".to_owned()), cx);
        })
    });
    collect(&mut visual, None);
    let bubbles: Vec<_> = BUBBLE_TAGS
        .iter()
        .filter_map(|tag| visual.debug_bounds(tag))
        .filter(|bubble| bubble.size.width > px(80.))
        .collect();
    let drag = |visual: &mut VisualTestContext, bubble: &Bounds<Pixels>| {
        let y = bubble.top() + px(18.);
        let start = point(bubble.left() + px(14.), y);
        let end = point(bubble.left() + px(44.), y);
        visual.simulate_mouse_down(start, MouseButton::Left, Default::default());
        visual.simulate_mouse_move(end, MouseButton::Left, Default::default());
        visual.simulate_mouse_up(end, MouseButton::Left, Default::default());
        collect(visual, None);
        visual.update(gpui_kit::base::TextSelection::selected_text)
    };
    let (index, selected) = bubbles
        .iter()
        .enumerate()
        .find_map(|(index, bubble)| {
            let selected = drag(&mut visual, bubble);
            (!selected.is_empty()).then_some((index, selected))
        })
        .expect("a demo message has a partial selection");
    assert_eq!(selected, "Have");
    let copy = |visual: &mut VisualTestContext, position| {
        visual.write_to_clipboard(gpui_kit::ClipboardItem::new_string(String::new()));
        visual.simulate_mouse_down(position, MouseButton::Right, Default::default());
        visual.simulate_mouse_up(position, MouseButton::Right, Default::default());
        collect(visual, Some(CONTEXT_MENU_TAG));
        let rows = menu_rows(visual);
        visual.update(|window, cx| {
            window.render_frame(cx);
            let mut menu = window.within("popup-menu");
            let index = rows
                .iter()
                .map(|row| row.index)
                .find(|&index| menu.find(index).label() == Some("Copy text"))
                .expect("message menu has the expected copy action");
            menu.click(index, cx);
        });
        visual
            .read_from_clipboard()
            .and_then(|item| item.text())
            .unwrap()
    };
    let other = bubbles
        .iter()
        .enumerate()
        .find(|(other_index, _)| *other_index != index)
        .expect("another demo message")
        .1;
    let other = point(other.left() + px(14.), other.top() + px(18.));
    let other_text = copy(&mut visual, other);
    assert!(!other_text.is_empty());
    assert_ne!(other_text, selected);
    collect(&mut visual, None);
    visual.update(gpui_kit::base::TextSelection::clear);
    assert_eq!(copy(&mut visual, other), other_text);
    collect(&mut visual, None);
    let bubble = &bubbles[index];
    assert_eq!(drag(&mut visual, bubble), selected);
    let position = point(bubble.left() + px(26.), bubble.top() + px(18.));
    assert_eq!(copy(&mut visual, position), selected);
}

#[gpui_kit::test]
fn nothing_is_copied_out_of_a_chat_that_forbids_it(cx: &mut TestAppContext) {
    let (handle, app) = mount(cx);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.simulate_resize(size(px(1280.), px(800.)));
    let open = |visual: &mut VisualTestContext, chat: &str| {
        visual.update(|_, cx| {
            app.update(cx, |state, cx| {
                state.set_actions_on_right_click(true, cx);
                state.select(Selection::Chat(chat.to_owned()), cx);
            })
        });
        collect(visual, None);
    };
    visual.update(|_, cx| {
        let store = app.read(cx).store.clone();
        store
            .set_meta("copy_blocked_chats", r#"["demo-chat-priya"]"#)
            .unwrap();
    });
    open(&mut visual, "demo-chat-priya");
    let bubble = BUBBLE_TAGS
        .iter()
        .filter_map(|tag| visual.debug_bounds(tag))
        .find(|bubble| bubble.size.width > px(80.))
        .expect("a message");
    let start = point(bubble.left() + px(14.), bubble.top() + px(18.));
    let end = point(bubble.left() + px(44.), start.y);
    let select = |visual: &mut VisualTestContext| {
        visual.simulate_mouse_down(start, MouseButton::Left, Default::default());
        visual.simulate_mouse_move(end, MouseButton::Left, Default::default());
        visual.simulate_mouse_up(end, MouseButton::Left, Default::default());
        collect(visual, None);
        visual.update(gpui_kit::base::TextSelection::selected_text)
    };
    assert_eq!(select(&mut visual), "");

    visual.write_to_clipboard(gpui_kit::ClipboardItem::new_string("before".into()));
    visual.simulate_mouse_down(start, MouseButton::Right, Default::default());
    visual.simulate_mouse_up(start, MouseButton::Right, Default::default());
    collect(&mut visual, Some(CONTEXT_MENU_TAG));
    let rows = menu_rows(&mut visual);
    visual.update(|window, cx| {
        window.render_frame(cx);
        let mut menu = window.within("popup-menu");
        let index = rows
            .iter()
            .map(|row| row.index)
            .find(|&index| menu.find(index).label() == Some("Copy text"))
            .expect("the copy action");
        menu.click(index, cx);
    });
    let clipboard = visual.read_from_clipboard().and_then(|item| item.text());
    assert_eq!(clipboard.as_deref(), Some("before"));

    open(&mut visual, "demo-chat-mara");
    let view_is_free = visual.update(|_, cx| !app_ui_kit::copy_guard::refused(cx));
    assert!(view_is_free, "the next chat can be copied from");
}
