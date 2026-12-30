use std::time::Duration;

use gpui_kit::{Modifiers, TestAppContext, VisualTestContext, point, px, size};

use crate::demo::MARA_ID;
use crate::layout_guard::frames::{collect, mount};

const HINT: &str = "profile-action-hint";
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

    let mut hint_over = |button: &'static str| {
        let button = visual.debug_bounds(button).expect("the card is shown");
        visual.simulate_mouse_move(button.center(), None, Modifiers::default());
        collect(&mut visual, None);
        let hint = visual.debug_bounds(HINT).expect("the button is named");
        assert!(hint.bottom() <= button.top(), "{hint:?} over {button:?}");
        hint
    };
    let call = hint_over("profile-video-call");
    let meeting = hint_over("profile-schedule-meeting");
    assert_ne!(call, meeting);
}
