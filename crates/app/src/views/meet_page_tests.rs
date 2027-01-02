use app_calendar::views::meet_page::JOIN_TAG;
use gpui_kit::{Modifiers, TestAppContext, VisualTestContext, px, size};
use state::app_state::TestAccount;

use crate::layout_guard::frames::{collect, mount};

const PAGE: &str = "shell/islands/main/meet";
const RAIL: &str = "rail/meet";

fn click(visual: &mut VisualTestContext, tag: &'static str) {
    let bounds = visual.debug_bounds(tag).expect(tag);
    visual.simulate_click(bounds.center(), Modifiers::default());
    visual.run_until_parked();
    collect(visual, None);
}

#[gpui_kit::test]
fn a_personal_account_joins_with_a_meeting_id_from_meet(cx: &mut TestAppContext) {
    let _lock = app_base::ui_locale::locale_test_lock();
    cx.executor().allow_parking();
    let (handle, app) = mount(cx);
    cx.update(|cx| cx.set_reduce_motion(true));
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.simulate_resize(size(px(900.), px(600.)));
    collect(&mut visual, None);
    assert!(visual.debug_bounds(RAIL).is_none(), "a work account");
    visual.update(|_, cx| {
        app.update(cx, |state, cx| {
            state.set_test_account(TestAccount::Personal);
            state.changed(cx);
        })
    });
    visual.run_until_parked();
    collect(&mut visual, None);
    click(&mut visual, RAIL);
    assert!(visual.debug_bounds(PAGE).is_some());
    assert!(visual.debug_bounds("shell/islands/sidebar").is_none());
    click(&mut visual, JOIN_TAG);
    let open = visual.update(|window, cx| {
        use gpui_kit::component::WindowExt as _;
        window.has_active_dialog(cx)
    });
    assert!(open);
}
