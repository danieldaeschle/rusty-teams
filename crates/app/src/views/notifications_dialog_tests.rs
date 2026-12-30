use app_people::views::notifications_dialog::open_notifications;
use gpui_kit::{Modifiers, TestAppContext, VisualTestContext, px, size};
use store::{ChannelNotificationLevel, ChannelNotifications};
use teams_core::DesktopNotifications;

use crate::layout_guard::frames::{collect, mount};

const CHAT: &str = "demo-chat-release";
const CHANNEL: &str = "demo-channel-1-1";

fn press(visual: &mut VisualTestContext, tag: &'static str) {
    let bounds = visual.debug_bounds(tag).expect(tag);
    visual.simulate_click(bounds.center(), Modifiers::default());
    collect(visual, None);
}

#[gpui_kit::test]
fn the_choices_of_a_chat_count_only_once_they_are_saved(cx: &mut TestAppContext) {
    let (handle, app) = mount(cx);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.simulate_resize(size(px(1000.), px(800.)));
    visual.update(|window, cx| open_notifications(&app, CHAT, window, cx));
    collect(&mut visual, None);
    let desktop = |visual: &mut VisualTestContext| {
        visual.read(|cx| app.read(cx).chat_desktop_notifications(CHAT))
    };

    press(&mut visual, "chat_menu.desktop_off");
    assert_eq!(desktop(&mut visual), DesktopNotifications::MatchAllChats);
    press(&mut visual, "notifications-dialog-save");
    assert_eq!(desktop(&mut visual), DesktopNotifications::Off);
    assert!(visual.debug_bounds("notifications-dialog").is_none());
}

#[gpui_kit::test]
fn a_channel_that_is_turned_off_tells_nothing_about_replies(cx: &mut TestAppContext) {
    let (handle, app) = mount(cx);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.simulate_resize(size(px(1000.), px(800.)));
    visual.update(|window, cx| {
        let all = ChannelNotifications {
            level: ChannelNotificationLevel::BannerAndFeed,
            include_replies: true,
        };
        app.update(cx, |state, cx| {
            state.set_channel_notifications(CHANNEL, all, cx)
        });
        open_notifications(&app, CHANNEL, window, cx);
    });
    collect(&mut visual, None);

    press(&mut visual, "sidebar.notify_off");
    press(&mut visual, "notifications-dialog-save");
    let saved = visual.read(|cx| app.read(cx).channel_notifications(CHANNEL));
    let off = ChannelNotifications {
        level: ChannelNotificationLevel::Off,
        include_replies: false,
    };
    assert_eq!(saved, Some(off));
}
