//! What a menu of `gpui-component` tells a screen reader.
use gpui_kit::component::menu::{PopupMenu, PopupMenuItem};
use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{
    AccessibleAction, App, Focusable as _, TestAppContext, VisualTestContext, Window, WindowOptions,
};
use serde_json::Value;

fn menu(cx: &mut TestAppContext) -> VisualTestContext {
    cx.update(gpui_kit::init);
    let handle = cx.update(|cx| {
        let build = |window: &mut Window, cx: &mut App| {
            let menu = PopupMenu::build(window, cx, |menu, window, cx| {
                menu.label("View")
                    .item(PopupMenuItem::new("Day").checked(false))
                    .item(PopupMenuItem::new("Week").checked(true))
                    .separator()
                    .item(PopupMenuItem::new("Print"))
                    .item(PopupMenuItem::new("Share").disabled(true))
                    .submenu("Color", window, cx, |menu, _, _| {
                        menu.item(PopupMenuItem::new("Red"))
                    })
            });
            menu.focus_handle(cx).focus(window, cx);
            menu
        };
        gpui_kit::open_window(WindowOptions::default(), cx, build)
            .unwrap()
            .0
    });
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.update(|window, _| window.activate_a11y_for_test());
    visual
}

fn tree(visual: &mut VisualTestContext) -> Value {
    let tree = visual.update(|window, cx| {
        window.render_frame(cx);
        window
            .debug_a11y_tree_json()
            .expect("an accessibility tree")
    });
    serde_json::from_str(&tree).unwrap()
}

/// The rows as "role name", with their state.
fn rows(visual: &mut VisualTestContext) -> Vec<String> {
    let tree = tree(visual);
    let nodes = tree["nodes"].as_object().expect("nodes").values();
    let mut rows: Vec<_> = nodes
        .map(|node| &node["aria"])
        .filter(|aria| aria["role"].as_str().unwrap().starts_with("MenuItem"))
        .map(|aria| {
            let word = |key: &str| aria[key].as_str().unwrap_or_default().to_owned();
            let off = if aria["disabled"] == true { " off" } else { "" };
            format!(
                "{} {} {}{off}",
                word("label"),
                word("role"),
                word("toggled")
            )
        })
        .collect();
    rows.sort();
    rows
}

fn focused(visual: &mut VisualTestContext) -> String {
    let tree = tree(visual);
    let id = tree["active_descendant_focus"].as_str().unwrap_or_default();
    let label = &tree["nodes"][id]["aria"]["label"];
    label.as_str().unwrap_or_default().to_owned()
}

#[gpui_kit::test]
fn a_menu_says_which_row_is_checked_and_has_no_empty_rows(cx: &mut TestAppContext) {
    let mut visual = menu(cx);
    assert_eq!(
        rows(&mut visual),
        [
            "Color MenuItem ",
            "Day MenuItemCheckBox False",
            "Print MenuItem ",
            "Share MenuItem  off",
            "View MenuItem  off",
            "Week MenuItemCheckBox True",
        ]
    );
}

#[gpui_kit::test]
fn the_arrow_keys_move_the_focus_of_a_screen_reader_in_a_menu(cx: &mut TestAppContext) {
    let mut visual = menu(cx);
    assert_eq!(focused(&mut visual), "");
    for row in ["View", "Day", "Week", "Print", "Color", "View"] {
        visual.simulate_keystrokes("down");
        assert_eq!(focused(&mut visual), row);
    }
}

#[gpui_kit::test]
fn a_submenu_opens_and_closes_at_the_request_of_a_screen_reader(cx: &mut TestAppContext) {
    use AccessibleAction::{Click, Collapse, Expand};
    let mut visual = menu(cx);
    let ask = |visual: &mut VisualTestContext, action| {
        tree(visual);
        visual.update(|window, cx| window.request_a11y_action_for_test("Color", action, cx));
    };
    for (open, close) in [(Expand, Collapse), (Click, Click)] {
        ask(&mut visual, open);
        assert_eq!(focused(&mut visual), "Red");
        ask(&mut visual, close);
        assert_eq!(focused(&mut visual), "Color");
    }
}
