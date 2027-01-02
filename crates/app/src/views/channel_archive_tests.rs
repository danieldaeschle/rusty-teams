use app_people::views::channel_admin_dialogs::confirm_archive_channel;
use gpui_kit::{Entity, Modifiers, TestAppContext, VisualTestContext, px, size};
use store::ChannelLock;
use teams_core::ChannelArchiving;

use crate::app_state::AppState;
use crate::layout_guard::frames::{collect, mount};
use state::team_admin::ChannelArchive;

const GENERAL: &str = "demo-channel-1-1";
const CHANNEL: &str = "demo-channel-1-2";
const JOINED: &str = "demo-channel-2-2";

fn archive_state(visual: &mut VisualTestContext, app: &Entity<AppState>) -> ChannelArchive {
    visual.read(|cx| app.read(cx).channel_archive(CHANNEL))
}

fn hidden(visual: &mut VisualTestContext, app: &Entity<AppState>) -> bool {
    visual.read(|cx| {
        (app.read(cx).sidebar.teams.iter())
            .any(|team| team.hidden_channel_ids.iter().any(|id| id == CHANNEL))
    })
}

fn notice(visual: &mut VisualTestContext, app: &Entity<AppState>) -> Option<String> {
    visual.read(|cx| {
        let notice = app.read(cx).notice.as_ref();
        notice.map(|notice| notice.text.to_string())
    })
}

#[gpui_kit::test]
fn an_owner_archives_a_channel_and_brings_it_back(cx: &mut TestAppContext) {
    cx.update(|cx| cx.set_reduce_motion(true));
    let (handle, app) = mount(cx);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.simulate_resize(size(px(1000.), px(800.)));
    collect(&mut visual, None);
    assert_eq!(archive_state(&mut visual, &app), ChannelArchive::Archive);
    visual.read(|cx| {
        assert_eq!(app.read(cx).channel_archive(GENERAL), ChannelArchive::None);
        assert_eq!(app.read(cx).channel_archive(JOINED), ChannelArchive::None);
    });

    visual.update(|window, cx| confirm_archive_channel(app.clone(), CHANNEL, window, cx));
    visual.run_until_parked();
    collect(&mut visual, None);
    assert_eq!(archive_state(&mut visual, &app), ChannelArchive::Archive);
    let confirm = visual.debug_bounds("archive-channel-confirm").unwrap();
    visual.simulate_click(confirm.center(), Modifiers::default());
    visual.run_until_parked();
    assert_eq!(archive_state(&mut visual, &app), ChannelArchive::Restore);
    assert!(hidden(&mut visual, &app));
    assert_eq!(
        notice(&mut visual, &app).as_deref(),
        Some("Successfully archived channel")
    );
    visual.read(|cx| {
        let state = app.read(cx);
        let lock = state.channel_access(CHANNEL).post_lock;
        assert_eq!(lock, Some(ChannelLock::ChannelArchived));
        assert!(!state.channel_admin(CHANNEL).can_edit);
        assert!(state.channel_admin(CHANNEL).can_delete);
    });

    app.update(&mut visual, |state, cx| {
        state.archive_channel(CHANNEL, ChannelArchiving::Restore, cx);
    });
    assert_eq!(archive_state(&mut visual, &app), ChannelArchive::Archive);
    assert!(!hidden(&mut visual, &app));
}
