use app_sidebar::views::create_channel_dialog::open_create_channel_dialog;
use gpui_kit::{Modifiers, TestAppContext, VisualTestContext, px, size};

use crate::layout_guard::frames::{collect, mount};

const SHARE_WITH_TEAM: &str = "create-channel-share-with-team";

fn choose(visual: &mut VisualTestContext, kind: &'static str) {
    let bounds = visual.debug_bounds(kind).expect(kind);
    visual.simulate_click(bounds.center(), Modifiers::default());
    collect(visual, None);
}

#[gpui_kit::test]
fn only_a_shared_channel_asks_whether_the_whole_team_is_in_it(cx: &mut TestAppContext) {
    let (handle, app) = mount(cx);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.simulate_resize(size(px(1000.), px(800.)));
    visual.update(|window, cx| {
        open_create_channel_dialog(app.clone(), "demo-team-1", window, cx);
    });
    collect(&mut visual, None);
    assert!(visual.debug_bounds(SHARE_WITH_TEAM).is_none());

    choose(&mut visual, "create-channel-shared");
    assert!(visual.debug_bounds(SHARE_WITH_TEAM).is_some());
    choose(&mut visual, SHARE_WITH_TEAM);
    assert!(visual.debug_bounds(SHARE_WITH_TEAM).is_some());

    choose(&mut visual, "create-channel-private");
    assert!(visual.debug_bounds(SHARE_WITH_TEAM).is_none());
}
