use app_people::views::channel_share_dialog::{
    SharePeople, open_share_with_own_team, open_share_with_people,
};
use gpui_kit::{Entity, Modifiers, TestAppContext, VisualTestContext, px, size};

use crate::app_state::AppState;
use crate::layout_guard::frames::{collect, mount};

const SHARED: &str = "demo-channel-shared";
const STANDARD: &str = "demo-channel-1-2";

fn notice(visual: &mut VisualTestContext, app: &Entity<AppState>) -> Option<String> {
    visual.read(|cx| {
        let notice = app.read(cx).notice.as_ref();
        notice.map(|notice| notice.text.to_string())
    })
}

fn click(visual: &mut VisualTestContext, tag: &'static str) {
    collect(visual, None);
    let bounds = visual.debug_bounds(tag).expect(tag);
    visual.simulate_click(bounds.center(), Modifiers::default());
    visual.run_until_parked();
}

#[gpui_kit::test]
fn an_owner_shares_a_channel_with_people(cx: &mut TestAppContext) {
    cx.update(|cx| cx.set_reduce_motion(true));
    let (handle, app) = mount(cx);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.simulate_resize(size(px(1000.), px(800.)));
    collect(&mut visual, None);
    visual.read(|cx| {
        assert!(app.read(cx).can_share_channel(SHARED));
        assert!(!app.read(cx).can_share_channel(STANDARD));
    });
    for (kind, expected) in [
        (SharePeople::Members, "Lea"),
        (SharePeople::TeamOwners, "Invites sent"),
    ] {
        visual.update(|window, cx| open_share_with_people(&app, SHARED, kind, window, cx));
        visual.run_until_parked();
        click(&mut visual, "share-channel-confirm");
        assert!(visual.debug_bounds("share-channel/people").is_some());
        visual.simulate_input("lea");
        visual.simulate_keystrokes("enter");
        click(&mut visual, "share-channel-confirm");
        let notice = notice(&mut visual, &app).expect("a notice");
        assert!(notice.contains(expected), "{notice}");
        collect(&mut visual, None);
        assert!(visual.debug_bounds("share-channel/people").is_none());
    }
}

#[gpui_kit::test]
fn an_owner_shares_a_channel_with_a_team_of_theirs(cx: &mut TestAppContext) {
    cx.update(|cx| cx.set_reduce_motion(true));
    let (handle, app) = mount(cx);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.simulate_resize(size(px(1000.), px(800.)));
    visual.update(|window, cx| open_share_with_own_team(&app, SHARED, window, cx));
    visual.run_until_parked();
    click(&mut visual, "share-channel-team-0");
    click(&mut visual, "share-channel-confirm");
    assert_eq!(
        notice(&mut visual, &app).as_deref(),
        Some("Everyone on the Platform team now has access to the channel.")
    );
}
