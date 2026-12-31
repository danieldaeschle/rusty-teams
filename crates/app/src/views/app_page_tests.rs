//! The page of an app beside the Activity list.

use gpui_kit::{Entity, TestAppContext, VisualTestContext};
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
