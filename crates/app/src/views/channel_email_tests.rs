use app_people::views::channel_email_dialog::open_channel_email;
use gpui_kit::{Entity, Modifiers, TestAppContext, VisualTestContext, px, size};

use crate::app_state::AppState;
use crate::layout_guard::frames::{collect, mount};

const OWNED: &str = "demo-channel-1-1";
const JOINED: &str = "demo-channel-2-1";

fn opened(cx: &mut TestAppContext, channel_id: &str) -> (VisualTestContext, Entity<AppState>) {
    cx.update(|cx| cx.set_reduce_motion(true));
    let (handle, app) = mount(cx);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.simulate_resize(size(px(1000.), px(800.)));
    collect(&mut visual, None);
    visual.update(|window, cx| open_channel_email(&app, channel_id, window, cx));
    visual.run_until_parked();
    collect(&mut visual, None);
    (visual, app)
}

fn press(visual: &mut VisualTestContext, tag: &'static str) {
    let bounds = visual.debug_bounds(tag).expect(tag);
    visual.simulate_click(bounds.center(), Modifiers::default());
    visual.run_until_parked();
    collect(visual, None);
}

fn notice(visual: &mut VisualTestContext, app: &Entity<AppState>) -> Option<String> {
    visual.read(|cx| {
        app.read(cx)
            .notice
            .as_ref()
            .map(|notice| notice.text.to_string())
    })
}

#[gpui_kit::test]
fn the_address_of_a_channel_is_copied_with_its_name(cx: &mut TestAppContext) {
    let (mut visual, app) = opened(cx, OWNED);
    press(&mut visual, "channel-email-confirm");
    assert!(visual.debug_bounds("channel-email-form").is_none());
    let copied = visual.update(|_, cx| cx.read_from_clipboard().and_then(|item| item.text()));
    assert_eq!(
        copied.as_deref(),
        Some("General - Platform <0a1b2c3d.contoso.com@emea.teams.ms>")
    );
    assert_eq!(
        notice(&mut visual, &app).as_deref(),
        Some("Channel email address copied to clipboard")
    );
}

#[gpui_kit::test]
fn only_who_may_change_the_address_sees_more_than_it(cx: &mut TestAppContext) {
    let (mut visual, app) = opened(cx, JOINED);
    assert!(visual.debug_bounds("channel-email-form").is_some());
    assert!(visual.debug_bounds("channel-email-remove").is_none());
    assert!(visual.debug_bounds("channel-email-advanced").is_none());
    assert!(visual.read(|cx| app.read(cx).channel_has_email(JOINED)));
}

#[gpui_kit::test]
fn removing_the_address_asks_first(cx: &mut TestAppContext) {
    let (mut visual, app) = opened(cx, OWNED);
    press(&mut visual, "channel-email-remove");
    press(&mut visual, "remove-channel-email-back");
    assert!(visual.debug_bounds("channel-email-form").is_some());
    assert_eq!(notice(&mut visual, &app), None);
    press(&mut visual, "channel-email-remove");
    press(&mut visual, "remove-channel-email-confirm");
    assert_eq!(
        notice(&mut visual, &app).as_deref(),
        Some("Channel email address removed")
    );
}

#[gpui_kit::test]
fn the_advanced_settings_open_with_who_can_write_now(cx: &mut TestAppContext) {
    let (mut visual, _) = opened(cx, OWNED);
    press(&mut visual, "channel-email-advanced");
    assert!(visual.debug_bounds("channel-email-sender-2").is_some());
    assert!(visual.debug_bounds("channel-email-problem").is_none());
    press(&mut visual, "channel-email-sender-1");
    press(&mut visual, "channel-email-confirm");
    assert!(visual.debug_bounds("channel-email-form").is_none());
}
