use gpui_kit::{Modifiers, TestAppContext, VisualTestContext, px, size};
use state::manage_channel::ChannelModeratorsLoad;

use super::manage_channel_page::open_manage_moderators_dialog;
use crate::layout_guard::frames::{collect, mount};

fn click(visual: &mut VisualTestContext, tag: &'static str) {
    collect(visual, None);
    let bounds = visual.debug_bounds(tag).expect(tag);
    visual.simulate_click(bounds.center(), Modifiers::default());
    visual.run_until_parked();
}

#[gpui_kit::test]
fn moderators_are_chosen_with_the_keys_and_saved_with_done(cx: &mut TestAppContext) {
    cx.update(|cx| cx.set_reduce_motion(true));
    let (handle, app) = mount(cx);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.simulate_resize(size(px(1000.), px(800.)));
    let members = visual.update(|window, cx| {
        app.update(cx, |state, cx| {
            state.open_manage_channel("demo-channel-1-2", cx);
        });
        let open = app.read(cx).manage_channel.as_ref().unwrap();
        let ChannelModeratorsLoad::Ready(members) = open.moderators.clone() else {
            panic!("the demo has members");
        };
        open_manage_moderators_dialog(app.clone(), members.clone(), window, cx);
        members
    });
    let named = |wanted: fn(&teams_core::ChannelModerator) -> bool| {
        members.iter().find(|member| wanted(member)).unwrap()
    };
    let owner = named(|member| member.owner);
    let moderator = named(|member| member.moderator);
    let member = named(|member| !member.owner && !member.moderator);
    visual.run_until_parked();
    collect(&mut visual, None);

    visual.simulate_input(&owner.name);
    visual.simulate_keystrokes("enter");
    visual.simulate_keystrokes("secondary-a backspace");
    visual.simulate_input(&member.name);
    visual.simulate_keystrokes("enter");
    let remove = format!("mod-remove/{}", moderator.user_id);
    click(&mut visual, remove.leak());
    click(&mut visual, "manage-moderators-done");

    visual.read(|cx| {
        let open = app.read(cx).manage_channel.as_ref().unwrap();
        let ChannelModeratorsLoad::Ready(saved) = &open.moderators else {
            panic!("still there");
        };
        let chosen: Vec<_> = (saved.iter())
            .filter(|person| person.moderator)
            .map(|person| &person.user_id)
            .collect();
        assert_eq!(chosen, [&member.user_id]);
    });
}
