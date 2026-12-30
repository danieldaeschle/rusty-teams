use app_people::views::workflows_dialog::open_workflows;
use gpui_kit::{TestAppContext, VisualTestContext, px, size};
use teams_core::WorkflowPlace;

use crate::app_state::AppState;
use crate::layout_guard::frames::{collect, mount};

const TASK: &str = "Notify when a task is completed";

#[gpui_kit::test]
fn workflows_show_the_templates_and_the_search_narrows_them(cx: &mut TestAppContext) {
    let (handle, app) = mount(cx);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.simulate_resize(size(px(1000.), px(800.)));
    visual.update(|window, cx| open_workflows(&app, "demo-chat-mara", window, cx));
    collect(&mut visual, None);
    let shown = |visual: &mut VisualTestContext, section: usize, title: &str| {
        let row: &'static str = format!("workflow/{section}/{title}").leak();
        visual.debug_bounds(row).is_some()
    };
    assert!(shown(&mut visual, 0, TASK));
    assert!(shown(
        &mut visual,
        1,
        "Post a list of open tasks every morning"
    ));
    assert!(shown(&mut visual, 2, "Start an approval"));

    visual.simulate_input("COMPLETED");
    collect(&mut visual, None);
    assert!(shown(&mut visual, 0, TASK));
    assert!(!shown(&mut visual, 0, "Start an approval"));
    assert!(!shown(&mut visual, 2, "Start an approval"));
}

#[gpui_kit::test]
fn the_notes_chat_has_no_workflows(cx: &mut TestAppContext) {
    let (_, app) = mount(cx);
    app.read_with(cx, |state, _| {
        assert!(state.can_set_up_workflows("demo-chat-mara"));
        assert!(!state.can_set_up_workflows("48:notes"));
        assert!(state.can_set_up_workflows("demo-channel-1-1"));
    });
}

#[gpui_kit::test]
fn a_shared_channel_sets_up_workflows_in_its_own_team(cx: &mut TestAppContext) {
    let (_, app) = mount(cx);
    app.read_with(cx, |state, _| {
        let group = |state: &AppState| match state.workflow_place("demo-channel-1-1") {
            WorkflowPlace::Channel { group_id, .. } => group_id,
            WorkflowPlace::Chat { .. } => None,
        };
        assert_eq!(group(state).as_deref(), Some("demo-team-1"));
        let host = Some("other-team");
        (state.store.set_channel_host("demo-channel-1-1", host)).unwrap();
        assert_eq!(group(state).as_deref(), host);
    });
}
