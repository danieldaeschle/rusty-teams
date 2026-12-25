//! What the title bar shows for the loaded accounts: the experimental account tabs. Here
//! because only the shell loads accounts.

use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{AnyWindowHandle, AppContext as _, Entity, TestAppContext, VisualTestContext};

use crate::app_state::AppState;
use crate::loaded_accounts::{self, MainRoot, tests};
use crate::user_activity::UserInput;
use crate::views::shell::{Startup, install_globals};

/// The main window of `first`.
fn main_window(first: &Entity<AppState>, cx: &mut TestAppContext) -> AnyWindowHandle {
    cx.update(|cx| {
        crate::theme::apply(cx);
        install_globals(first, UserInput::new(), cx);
        crate::agents::install(first.clone(), cx);
        gpui_kit::open_window(gpui_kit::WindowOptions::default(), cx, |window, cx| {
            cx.new(|cx| MainRoot::new(None, Startup::default(), window, cx))
        })
        .expect("open the main window")
        .0
    })
}

fn context(window: AnyWindowHandle, cx: &mut TestAppContext) -> VisualTestContext {
    let mut visual = VisualTestContext::from_window(window, cx);
    visual.run_until_parked();
    visual
}

/// The debug selector of the tab at `index`.
fn tab_selector(index: usize) -> &'static str {
    Box::leak(format!("shell/title-bar/account-tabs/tab-{index}").into_boxed_str())
}

/// The rendered account tabs, counted by their debug selectors.
fn tab_count(visual: &mut VisualTestContext) -> usize {
    (0..)
        .take_while(|index| visual.debug_bounds(tab_selector(*index)).is_some())
        .count()
}

fn tab_bounds(visual: &mut VisualTestContext, index: usize) -> gpui_kit::Bounds<gpui_kit::Pixels> {
    visual
        .debug_bounds(tab_selector(index))
        .expect("the tab is rendered")
}

#[gpui_kit::test]
fn the_title_bar_shows_a_tab_per_loaded_account(cx: &mut TestAppContext) {
    let (_accounts, first, _second) = tests::two_accounts(cx);
    let mut visual = context(main_window(&first, cx), cx);
    assert_eq!(tab_count(&mut visual), 0, "the tabs start off");

    cx.update(|cx| loaded_accounts::set_account_tabs(true, cx));
    visual.run_until_parked();
    assert_eq!(
        tab_count(&mut visual),
        2,
        "one tab per loaded account, the waiting one too"
    );
    assert!(
        visual
            .debug_bounds("shell/title-bar/account-tabs/badge-1")
            .is_some(),
        "the waiting account's unread chats show on its tab"
    );

    cx.update(|cx| loaded_accounts::set_account_tabs(false, cx));
    visual.run_until_parked();
    assert_eq!(tab_count(&mut visual), 0, "the setting turns the tabs off");
}

#[gpui_kit::test]
fn a_single_account_shows_no_tabs(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    let accounts = cx.update(|cx| loaded_accounts::install(loaded_accounts::OnExit::default(), cx));
    let first = tests::open(&accounts, tests::FIRST, cx);
    cx.run_until_parked();
    let mut visual = context(main_window(&first, cx), cx);

    cx.update(|cx| loaded_accounts::set_account_tabs(true, cx));
    visual.run_until_parked();
    assert_eq!(
        tab_count(&mut visual),
        0,
        "a single account needs no tabs, like the rail's account group"
    );
}

#[gpui_kit::test]
fn four_account_tabs_leave_room_for_the_search_and_the_controls(cx: &mut TestAppContext) {
    let (_accounts, homes) = tests::demo_accounts("account-tabs-demo", cx);
    let mut visual = context(main_window(&homes[0], cx), cx);
    cx.update(|cx| loaded_accounts::set_account_tabs(true, cx));
    visual.run_until_parked();
    assert_eq!(tab_count(&mut visual), 4, "one tab per demo account");
    let width = visual.update(|window, _| f32::from(window.viewport_size().width));
    // The search takes the room the tabs leave; the span is measured while painting, so
    // the search lands where it belongs a frame after the tabs render.
    let mut search = None;
    let mut trailing = None;
    for _ in 0..10 {
        visual.update(|window, cx| window.render_frame(cx));
        let tabs_end = f32::from(tab_bounds(&mut visual, 3).right());
        search = visual.debug_bounds("shell/title-bar/search");
        trailing = visual.debug_bounds("shell/title-bar/trailing");
        if search.is_some_and(|search| f32::from(search.left()) >= tabs_end)
            && trailing.is_some_and(|trailing| f32::from(trailing.right()) <= width)
        {
            break;
        }
    }
    let search = search.expect("the search stays visible beside the tabs");
    let trailing = trailing.expect("the controls stay visible beside the tabs");
    assert!(
        f32::from(trailing.right()) <= width,
        "the controls leave the window: {trailing:?}"
    );
}

#[gpui_kit::test]
fn a_tab_click_shows_its_account(cx: &mut TestAppContext) {
    let (accounts, first, second) = tests::two_accounts(cx);
    let mut visual = context(main_window(&first, cx), cx);
    cx.update(|cx| loaded_accounts::set_account_tabs(true, cx));
    visual.run_until_parked();
    // The islands rise into place after the start (`splash::CONTENT_RISE`, wall-clock
    // timed): clicked before it ends the click lands on the splash.
    std::thread::sleep(crate::views::splash::CONTENT_RISE * 2);
    let bounds = tab_bounds(&mut visual, 1);

    visual.simulate_click(bounds.center(), Default::default());
    cx.run_until_parked();
    cx.update(|cx| {
        assert_eq!(accounts.read(cx).shown(cx), Some(second.clone()));
        assert!(second.read(cx).shown && !first.read(cx).shown);
    });
}
