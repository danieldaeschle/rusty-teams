//! The page of an app beside the Activity list.

use gpui_kit::{
    Entity, ScrollDelta, ScrollWheelEvent, TestAppContext, VisualTestContext, point, px,
};
use state::app_page::{AppLink, AppPage};

use crate::app_state::{AppEvent, AppState, Selection};
use crate::layout_guard::frames::{collect, mount};
use crate::views::shortcuts::{GoBack, OpenActivity, OpenCalendar};

const PAGE: &str = "shell/islands/main/app-page";

#[track_caller]
fn open_page(visual: &mut VisualTestContext, app: &Entity<AppState>) {
    visual.dispatch_action(OpenActivity);
    collect(visual, None);
    app.update(visual, |state, cx| {
        let link = "https://teams.microsoft.com/l/entity/app-1/home";
        state.app_page = Some(AppPage {
            id: 1,
            link: AppLink::parse(link).expect("a link to an app"),
            whole_window: false,
            page: None,
        });
        cx.emit(AppEvent::Sidebar);
        cx.notify();
    });
    collect(visual, None);
    assert!(visual.debug_bounds(PAGE).is_some());
    assert!(
        visual.debug_bounds("shell/islands/sidebar").is_some(),
        "the list stays"
    );
}

#[gpui_kit::test]
fn the_page_of_an_app_stands_beside_the_activity_list_until_something_else_opens(
    cx: &mut TestAppContext,
) {
    let (handle, app) = mount(cx);
    let mut visual = VisualTestContext::from_window(handle, cx);
    collect(&mut visual, None);
    let closed = |visual: &mut VisualTestContext| {
        collect(visual, None);
        assert!(visual.debug_bounds(PAGE).is_none());
        assert!(app.read_with(visual, |state, _| state.app_page.is_none()));
    };

    open_page(&mut visual, &app);
    visual.dispatch_action(OpenCalendar);
    closed(&mut visual);

    open_page(&mut visual, &app);
    visual.dispatch_action(GoBack);
    closed(&mut visual);

    open_page(&mut visual, &app);
    app.update(&mut visual, |state, cx| {
        state.select(Selection::Chat("demo-chat-mara".into()), cx);
    });
    closed(&mut visual);

    open_page(&mut visual, &app);
    app.update(&mut visual, |state, cx| {
        let team = state.sidebar.teams[0].team.id.clone();
        state.open_manage_team(&team, cx);
    });
    closed(&mut visual);
    assert!(
        visual
            .debug_bounds("shell/islands/main/manage-team")
            .is_some()
    );
}

#[gpui_kit::test]
fn an_app_from_the_app_bar_takes_the_place_of_the_list_and_the_chat(cx: &mut TestAppContext) {
    let (handle, app) = mount(cx);
    let mut visual = VisualTestContext::from_window(handle, cx);
    collect(&mut visual, None);
    visual.dispatch_action(OpenCalendar);
    collect(&mut visual, None);
    app.update(&mut visual, |state, cx| {
        let link = "https://teams.microsoft.com/l/entity/demo-app-tasks/home";
        state.app_page = Some(AppPage {
            id: 1,
            link: AppLink::parse(link).expect("a link to an app"),
            whole_window: true,
            page: None,
        });
        cx.emit(AppEvent::Sidebar);
        cx.notify();
    });
    collect(&mut visual, None);
    assert!(visual.debug_bounds(PAGE).is_some());
    assert!(visual.debug_bounds("shell/islands/sidebar").is_none());

    let chat = visual.debug_bounds("rail/chat").unwrap();
    visual.simulate_click(chat.center(), Default::default());
    collect(&mut visual, None);
    assert!(visual.debug_bounds(PAGE).is_none());
    assert!(visual.debug_bounds("shell/islands/sidebar").is_some());
}

#[gpui_kit::test]
fn more_apps_shows_a_line_where_apps_are_hidden(cx: &mut TestAppContext) {
    let (handle, app) = mount(cx);
    cx.update(|cx| cx.set_reduce_motion(true));
    app.update(cx, |state, cx| {
        let sample = state.personal_apps.list.last().unwrap().clone();
        for number in 0..24 {
            let mut more = sample.clone();
            more.app.app_id = format!("many-{number}");
            state.personal_apps.list.push(more);
        }
        cx.notify();
    });
    let mut visual = VisualTestContext::from_window(handle, cx);
    collect(&mut visual, None);
    let more = visual.debug_bounds("shell/islands/rail/more-apps").unwrap();
    visual.simulate_click(more.center(), Default::default());
    collect(&mut visual, None);
    assert!(visual.debug_bounds("more-apps/line-top").is_none());
    let bottom = visual.debug_bounds("more-apps/line-bottom").unwrap();
    let panel = visual.debug_bounds("shell/more-apps-panel").unwrap();
    assert_eq!(bottom.left(), panel.left());
    assert_eq!(bottom.right(), panel.right());

    for (by, top, end) in [(-60., true, true), (-5000., true, false)] {
        visual.simulate_event(ScrollWheelEvent {
            position: panel.center(),
            delta: ScrollDelta::Pixels(point(px(0.), px(by))),
            ..Default::default()
        });
        collect(&mut visual, None);
        assert_eq!(visual.debug_bounds("more-apps/line-top").is_some(), top);
        assert_eq!(visual.debug_bounds("more-apps/line-bottom").is_some(), end);
    }
}

#[gpui_kit::test]
fn more_apps_finds_an_app_and_pins_it(cx: &mut TestAppContext) {
    let (handle, app) = mount(cx);
    cx.update(|cx| cx.set_reduce_motion(true));
    let mut visual = VisualTestContext::from_window(handle, cx);
    collect(&mut visual, None);
    assert!(visual.debug_bounds("rail/demo-app-tasks").is_some());
    let more = visual.debug_bounds("shell/islands/rail/more-apps").unwrap();
    visual.simulate_click(more.center(), Default::default());
    collect(&mut visual, None);
    assert!(visual.debug_bounds("shell/more-apps-panel").is_some());
    assert!(visual.debug_bounds("more-apps/demo-app-rooms").is_some());
    visual.simulate_input("expen");
    collect(&mut visual, None);
    assert!(visual.debug_bounds("more-apps/demo-app-rooms").is_none());
    assert!(visual.debug_bounds("more-apps/demo-app-expenses").is_some());

    app.update(&mut visual, |state, cx| {
        state.pin_app("demo-app-expenses", true, cx)
    });
    collect(&mut visual, None);
    assert!(visual.debug_bounds("more-apps/demo-app-expenses").is_none());
    assert!(visual.debug_bounds("rail/demo-app-expenses").is_some());
}
