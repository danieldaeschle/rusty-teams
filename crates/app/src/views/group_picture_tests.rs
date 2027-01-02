//! The pictures that Teams offers in the dialog of a group picture.

use app_conversation::views::group_picture::{
    GROUP_PICTURE_BACK, GROUP_PICTURE_DIALOG, GROUP_PICTURE_EMOJI_BUTTON, GROUP_PICTURE_REMOVE,
    GROUP_PICTURE_SAVE, PictureOf, open_group_picture_dialog,
};
use gpui_kit::{Modifiers, TestAppContext, VisualTestContext, px, size};
use serde_json::Value;

use super::calls_page_key_tests::press_key;
use super::chat_list_speech_tests::nodes;
use super::dialog_speech_tests::{chat, focused, show};
use crate::demo::RELEASE_CHAT;
use crate::i18n::locale_test_lock;
use crate::layout_guard::frames::collect;

fn chosen(visual: &mut VisualTestContext) -> Vec<Value> {
    let pictures = nodes(visual, "RadioButton", "").into_iter();
    let chosen = pictures.filter(|picture| picture["selected"] == true);
    chosen.map(|picture| picture["label"].clone()).collect()
}

fn press(visual: &mut VisualTestContext, key: &str) {
    visual.simulate_keystrokes(key);
    collect(visual, None);
}

#[gpui_kit::test]
fn a_picture_of_teams_is_chosen_with_the_mouse_and_the_keyboard(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, app) = chat(cx);
    show(&mut visual, &app, |app, window, cx| {
        open_group_picture_dialog(
            app.clone(),
            PictureOf::Chat(RELEASE_CHAT.into()),
            window,
            cx,
        )
    });
    let names = nodes(&mut visual, "RadioButton", "");
    assert_eq!(names.len(), 35);
    assert!(
        names
            .iter()
            .all(|name| !name["label"].as_str().unwrap().contains('.')),
        "{names:?}"
    );
    let tile = |visual: &mut VisualTestContext, name: &str| {
        let tag = format!("shell/islands/main/group-picture-preset/{name}");
        visual.debug_bounds(tag.leak()).expect("a picture")
    };
    let dialog = visual.debug_bounds(GROUP_PICTURE_DIALOG).unwrap();
    let (first, last) = (
        tile(&mut visual, "beetle"),
        tile(&mut visual, "celebration"),
    );
    assert!(first.left() >= dialog.left() && last.right() <= dialog.right());
    assert!(last.bottom() <= visual.debug_bounds(GROUP_PICTURE_SAVE).unwrap().top());

    assert!(chosen(&mut visual).is_empty());
    visual.simulate_click(first.center(), Modifiers::default());
    collect(&mut visual, None);
    assert_eq!(chosen(&mut visual), ["Beetle"]);

    for _ in 0..12 {
        if focused(&mut visual)["label"] == "Beetle" {
            break;
        }
        press(&mut visual, "tab");
    }
    for (key, name) in [
        ("right", "Unicorn"),
        ("down", "Holding magic"),
        ("left", "Fostering innovation"),
        ("end", "Celebration"),
        ("down", "Celebration"),
    ] {
        press(&mut visual, key);
        assert_eq!(focused(&mut visual)["label"], name);
    }
    visual.simulate_resize(size(px(640.), px(480.)));
    collect(&mut visual, None);
    press(&mut visual, "home");
    press(&mut visual, "end");
    let (last, save) = (
        tile(&mut visual, "celebration"),
        visual.debug_bounds(GROUP_PICTURE_SAVE).unwrap(),
    );
    assert!(last.bottom() <= save.top(), "{last:?} {save:?}");
    assert!(save.bottom() <= px(480.), "{save:?}");

    press_key(&mut visual, "space");
    collect(&mut visual, None);
    assert_eq!(chosen(&mut visual), ["Celebration"]);
}

#[gpui_kit::test]
fn a_team_has_no_pictures_of_teams(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, app) = chat(cx);
    show(&mut visual, &app, |app, window, cx| {
        let team = PictureOf::Team("demo-team-1".into());
        open_group_picture_dialog(app.clone(), team, window, cx)
    });
    assert!(visual.debug_bounds(GROUP_PICTURE_DIALOG).is_some());
    assert!(nodes(&mut visual, "RadioButton", "").is_empty());
}

#[gpui_kit::test]
fn an_emoji_becomes_the_picture(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    cx.executor().allow_parking();
    let (mut visual, app) = chat(cx);
    show(&mut visual, &app, |app, window, cx| {
        let chat = PictureOf::Chat(RELEASE_CHAT.into());
        open_group_picture_dialog(app.clone(), chat, window, cx)
    });
    let click = |visual: &mut VisualTestContext, tag: &'static str| {
        let button = visual.debug_bounds(tag).expect(tag);
        visual.simulate_click(button.center(), Modifiers::default());
        visual.run_until_parked();
        collect(visual, None);
    };
    click(&mut visual, GROUP_PICTURE_EMOJI_BUTTON);
    assert!(visual.debug_bounds(GROUP_PICTURE_REMOVE).is_none());
    assert!(chosen(&mut visual).is_empty());
    let first = focused(&mut visual)["label"].clone();
    press(&mut visual, "down");
    press(&mut visual, "right");
    let second = focused(&mut visual)["label"].clone();
    assert_ne!(first, second);
    press_key(&mut visual, "space");
    collect(&mut visual, None);
    assert_eq!(chosen(&mut visual), [second]);

    press(&mut visual, "end");
    assert_eq!(focused(&mut visual)["role"], "RadioButton", "it is drawn");
    press(&mut visual, "home");
    assert_eq!(focused(&mut visual)["label"], first);

    click(&mut visual, GROUP_PICTURE_BACK);
    assert_eq!(nodes(&mut visual, "RadioButton", "").len(), 35);
    assert!(chosen(&mut visual).is_empty());
    assert_eq!(focused(&mut visual)["role"], "RadioButton");
    assert!(
        visual.debug_bounds(GROUP_PICTURE_REMOVE).is_none(),
        "Save is next"
    );
}
