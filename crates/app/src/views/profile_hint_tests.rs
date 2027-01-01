use std::sync::Arc;
use std::time::Duration;

use gpui_kit::{Modifiers, TestAppContext, VisualTestContext, point, px, size};

use crate::demo::MARA_ID;
use crate::layout_guard::frames::{collect, mount};

const HINT: &str = "profile-action-hint";
const MOVES: usize = 10;
const PAST_SHOW_DELAY: Duration = Duration::from_secs(1);

#[gpui_kit::test]
fn the_profile_card_under_the_mouse_names_its_buttons(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let (handle, app) = mount(cx);
    // A profile that arrives during the test makes the card grow under the mouse.
    app.update(cx, |state, _| {
        state.profiles.entry(MARA_ID.into()).or_default().fetching = true
    });
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.simulate_resize(size(px(1280.), px(800.)));
    collect(&mut visual, None);
    let row = crate::views::sidebar::chat_row_selector("demo-chat-mara").leak();
    let row = visual.debug_bounds(row).expect("the chat is listed");
    let picture = point(row.left() + px(28.), row.center().y);
    visual.simulate_mouse_move(picture, None, Modifiers::default());
    visual.executor().advance_clock(PAST_SHOW_DELAY);
    collect(&mut visual, None);

    // The profile loads meanwhile, and the card moves its buttons to make room for it.
    let mut hint_over = |tag: &'static str| {
        for _ in 0..MOVES {
            let button = visual.debug_bounds(tag).expect("the card is shown");
            visual.simulate_mouse_move(button.center(), None, Modifiers::default());
            collect(&mut visual, None);
            let hint = visual.debug_bounds(HINT);
            if let Some(hint) = hint.filter(|_| visual.debug_bounds(tag) == Some(button)) {
                assert!(hint.bottom() <= button.top(), "{hint:?} over {button:?}");
                return hint;
            }
        }
        panic!("{tag} is not named");
    };
    let call = hint_over("profile-video-call");
    let meeting = hint_over("profile-schedule-meeting");
    assert_ne!(call, meeting);
}

/// The own card has buttons beside the name, whose names are shown below them.
#[gpui_kit::test]
fn the_own_card_under_the_mouse_names_what_can_be_changed(cx: &mut TestAppContext) {
    for name in ["Mara", "Mara Lindqvist-Oyelaran de la Fuente"] {
        let (handle, app) = mount(cx);
        app.update(cx, |state, _| {
            let entry = state.profiles.entry(MARA_ID.into()).or_default();
            let mut profile = crate::demo_profiles::profile(MARA_ID).unwrap();
            profile.display_name = Some(name.into());
            (entry.profile, entry.fetching) = (Some(Arc::new(profile)), true);
        });
        let mut visual = VisualTestContext::from_window(handle, cx);
        visual.simulate_resize(size(px(1280.), px(800.)));
        collect(&mut visual, None);
        let row = crate::views::sidebar::chat_row_selector("demo-chat-mara").leak();
        let row = visual.debug_bounds(row).expect("the chat is listed");
        let picture = point(row.left() + px(28.), row.center().y);
        visual.simulate_mouse_move(picture, None, Modifiers::default());
        visual.executor().advance_clock(PAST_SHOW_DELAY);
        collect(&mut visual, Some("profile-pronouns"));
        // Not before: a chat list that loads later would show the other person of this chat.
        app.update(cx, |state, cx| {
            state.directory.me.as_mut().unwrap().user_id = MARA_ID.into();
            cx.notify();
        });
        collect(&mut visual, Some("profile-record-name"));
        for tag in [
            "profile-say-name",
            "profile-record-name",
            "profile-pronouns",
        ] {
            let button = visual.debug_bounds(tag).expect("the card is shown");
            visual.simulate_mouse_move(button.center(), None, Modifiers::default());
            collect(&mut visual, None);
            let hint = visual.debug_bounds(HINT).expect("its name is shown");
            let gap = hint.top() - button.bottom();
            assert!(gap >= px(0.) && gap < px(8.), "{hint:?} under {button:?}");
        }
    }
}
