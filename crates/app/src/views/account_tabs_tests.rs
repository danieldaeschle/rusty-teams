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
    let visual = VisualTestContext::from_window(window, cx);
    visual.run_until_parked();
    visual
}

/// The debug selector of the tab at `index`.
fn tab_selector(index: usize) -> &'static str {
    Box::leak(format!("shell/title-bar/account-tabs/tab-{index}").into_boxed_str())
}

/// Leaks `text`, so `debug_bounds` can hold it for the rest of the run.
fn leaked(text: String) -> &'static str {
    Box::leak(text.into_boxed_str())
}

/// The debug selector of the module icon of `module` on the tab at `index`.
fn module_selector(index: usize, module: &str) -> &'static str {
    leaked(format!(
        "shell/title-bar/account-tabs/tab-{index}/module-{module}"
    ))
}

/// The debug selector of the unread count of `module` on the tab at `index`.
fn module_count_selector(index: usize, module: &str) -> &'static str {
    leaked(format!(
        "shell/title-bar/account-tabs/tab-{index}/module-{module}/count"
    ))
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

/// The debug selector of the "More accounts" entry that stands for the tabs that did not fit.
const OVERFLOW_TAG: &str = "shell/title-bar/account-tabs/overflow";
/// The debug selector of the summed unread badge on the overflow entry.
const OVERFLOW_BADGE_TAG: &str = "shell/title-bar/account-tabs/overflow/unread";

/// The debug selector of the unread badge on the overflow menu's row at `position`.
fn overflow_menu_badge(position: usize) -> &'static str {
    leaked(format!("account-tabs/overflow-unread/{position}"))
}

/// Which demo accounts carry unread chats, by tab index: whether the tab shows its badge at a
/// width where every tab is full. The shown tab hides its badge.
fn tab_unread(visual: &mut VisualTestContext) -> [bool; 4] {
    core::array::from_fn(|index| {
        visual
            .debug_bounds(leaked(format!(
                "shell/title-bar/account-tabs/badge-{index}"
            )))
            .is_some()
    })
}

/// Renders `frames` frames, so measured layouts settle.
fn settle(visual: &mut VisualTestContext, frames: usize) {
    for _ in 0..frames {
        visual.update(|window, cx| window.render_frame(cx));
    }
}

/// Opens the overflow menu of the "More accounts" entry, waiting for it to paint.
fn open_overflow_menu(visual: &mut VisualTestContext) {
    let bounds = visual
        .debug_bounds(OVERFLOW_TAG)
        .expect("the overflow entry is rendered");
    visual.simulate_click(bounds.center(), Default::default());
    let mut frames = 0;
    while visual.debug_bounds("popup-menu").is_none() {
        assert!(frames < 100, "the overflow menu did not open");
        visual
            .executor()
            .advance_clock(std::time::Duration::from_millis(50));
        std::thread::sleep(std::time::Duration::from_millis(50));
        visual.run_until_parked();
        visual.update(|window, cx| window.render_frame(cx));
        frames += 1;
    }
    visual.update(|window, cx| window.render_frame(cx));
}

/// The debug selector of the unread badge on the menu row of the Fabrikam demo org, as the
/// widget builds it: `account-tabs/menu-unread/{org id}`. The tests pin the demo ids, so a
/// change there fails here instead of passing silently.
const FABRIKAM_MENU_BADGE: &str = "account-tabs/menu-unread/00000000-0000-4000-8000-00000000fab1";
/// The same for the Northwind demo org, the one without unread chats.
const NORTHWIND_MENU_BADGE: &str = "account-tabs/menu-unread/00000000-0000-4000-8000-0000000000aa";

/// The demo orgs of `state`, in the account menu's order.
fn orgs_of(state: &Entity<AppState>, cx: &mut TestAppContext) -> Vec<app_base::orgs::Org> {
    cx.update(|cx| state.read(cx).orgs.list.clone())
}

/// Clicks the tab at `index`.
fn click_tab(visual: &mut VisualTestContext, index: usize) {
    let bounds = tab_bounds(visual, index);
    visual.simulate_click(bounds.center(), Default::default());
}

/// Opens the org dropdown of the tab at `index`, waiting for the menu to paint.
fn open_menu(visual: &mut VisualTestContext, index: usize) {
    click_tab(visual, index);
    let mut frames = 0;
    while visual.debug_bounds("popup-menu").is_none() {
        assert!(frames < 100, "the org dropdown did not open");
        visual
            .executor()
            .advance_clock(std::time::Duration::from_millis(50));
        std::thread::sleep(std::time::Duration::from_millis(50));
        visual.run_until_parked();
        visual.update(|window, cx| window.render_frame(cx));
        frames += 1;
    }
    visual.update(|window, cx| window.render_frame(cx));
}

/// The notification center the main window made, for the toast counts.
fn toast_center(cx: &mut TestAppContext) -> Entity<crate::notify::NotificationCenter> {
    cx.update(|cx| crate::views::shell::notification_center(cx))
        .expect("the main window made the notification center")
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
fn a_single_account_keeps_the_slim_chrome_even_expanded(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    let accounts = cx.update(|cx| loaded_accounts::install(loaded_accounts::OnExit::default(), cx));
    let first = tests::open(&accounts, tests::FIRST, cx);
    cx.run_until_parked();
    let mut visual = context(main_window(&first, cx), cx);

    cx.update(|cx| {
        loaded_accounts::set_account_tabs(true, cx);
        loaded_accounts::set_expanded_tabs(true, cx);
    });
    visual.run_until_parked();
    for _ in 0..3 {
        visual.update(|window, cx| window.render_frame(cx));
    }
    let bar = visual
        .debug_bounds("shell/title-bar")
        .expect("the title bar renders");
    assert!(
        (f32::from(bar.size.height) - 48.).abs() < 0.5,
        "the chrome grows only when the tab bar renders: {}",
        bar.size.height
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
    let mut tabs_end = 0.;
    for _ in 0..3 {
        visual.update(|window, cx| window.render_frame(cx));
        tabs_end = f32::from(tab_bounds(&mut visual, 3).right());
        search = visual.debug_bounds("shell/title-bar/search");
        trailing = visual.debug_bounds("shell/title-bar/trailing");
    }
    let search = search.expect("the search stays visible beside the tabs");
    let trailing = trailing.expect("the controls stay visible beside the tabs");
    assert!(
        f32::from(search.left()) >= tabs_end,
        "the search overlaps the tabs: {search:?} starts before they end at {tabs_end}"
    );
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

#[gpui_kit::test]
fn the_active_tabs_dropdown_lists_the_orgs_with_the_shown_one_first(cx: &mut TestAppContext) {
    let (_accounts, first, _second) = tests::two_accounts(cx);
    let mut visual = context(main_window(&first, cx), cx);
    cx.update(|cx| loaded_accounts::set_account_tabs(true, cx));
    visual.run_until_parked();
    // The islands rise into place after the start (`splash::CONTENT_RISE`, wall-clock
    // timed): clicked before it ends the click lands on the splash.
    std::thread::sleep(crate::views::splash::CONTENT_RISE * 2);

    let orgs = orgs_of(&first, cx);
    let (home, fabrikam, northwind) = (orgs[0].clone(), orgs[1].clone(), orgs[2].clone());
    assert!(
        !home.guest && fabrikam.guest && northwind.guest,
        "demo order"
    );
    assert_eq!(fabrikam.id, state::demo::DEMO_FABRIKAM_ORG, "demo order");
    assert_eq!(northwind.id, state::demo::DEMO_NORTHWIND_ORG, "demo order");

    open_menu(&mut visual, 0);
    visual.update(|window, _| {
        let menu = window.within("popup-menu");
        assert_eq!(
            menu.find(0usize).label(),
            Some(home.name.as_str()),
            "the org the account shows comes first"
        );
        assert_eq!(
            menu.find(0usize).checked(),
            Some(true),
            "the shown org carries the checkmark"
        );
        assert_eq!(menu.find(2usize).label(), Some(fabrikam.name.as_str()));
        assert_eq!(menu.find(2usize).checked(), Some(false));
        assert_eq!(menu.find(3usize).label(), Some(northwind.name.as_str()));
        assert!(
            menu.try_find(4usize).is_none(),
            "an org that is on is never greyed"
        );
    });
    assert!(
        visual.debug_bounds(FABRIKAM_MENU_BADGE).is_some(),
        "the guest org's unread chats badge its row"
    );
    assert!(
        visual.debug_bounds(NORTHWIND_MENU_BADGE).is_none(),
        "no badge without unread chats"
    );
}

#[gpui_kit::test]
fn a_greyed_org_toggles_back_on_without_switching(cx: &mut TestAppContext) {
    let (accounts, first, _second) = tests::two_accounts(cx);
    let mut visual = context(main_window(&first, cx), cx);
    cx.update(|cx| loaded_accounts::set_account_tabs(true, cx));
    let org = tests::guest(&first, cx);
    let slot = tests::slot(tests::FIRST);
    cx.update(|cx| loaded_accounts::set_org_active(slot.clone(), org.clone(), false, cx));
    cx.run_until_parked();
    std::thread::sleep(crate::views::splash::CONTENT_RISE * 2);
    let home = orgs_of(&first, cx)
        .into_iter()
        .find(|org| !org.guest)
        .expect("the home org");

    open_menu(&mut visual, 0);
    visual.update(|window, _| {
        let menu = window.within("popup-menu");
        assert_eq!(
            menu.find(4usize).label(),
            Some(org.name.as_str()),
            "the turned-off org is listed, not hidden"
        );
        assert_eq!(
            menu.find(4usize).checked(),
            Some(false),
            "the turned-off org carries no checkmark"
        );
    });
    visual.update(|window, cx| window.within("popup-menu").click(4usize, cx));
    cx.run_until_parked();
    cx.update(|cx| {
        assert!(
            loaded_accounts::is_org_active(&slot, &org, cx),
            "the click turned the org back on"
        );
        assert_eq!(
            accounts.read(cx).shown(cx),
            Some(first.clone()),
            "the account stays shown"
        );
        assert!(
            first.read(cx).orgs.is_active(&home),
            "the home org stays shown"
        );
    });
}

#[gpui_kit::test]
fn picking_an_org_in_the_dropdown_shows_it(cx: &mut TestAppContext) {
    let (accounts, first, _second) = tests::two_accounts(cx);
    let mut visual = context(main_window(&first, cx), cx);
    cx.update(|cx| loaded_accounts::set_account_tabs(true, cx));
    visual.run_until_parked();
    std::thread::sleep(crate::views::splash::CONTENT_RISE * 2);
    let orgs = orgs_of(&first, cx);
    let (home, fabrikam) = (orgs[0].clone(), orgs[1].clone());

    open_menu(&mut visual, 0);
    visual.update(|window, cx| window.within("popup-menu").click(2usize, cx));
    cx.run_until_parked();
    cx.update(|cx| {
        let shown = accounts
            .read(cx)
            .shown(cx)
            .expect("the account stays shown");
        assert_eq!(
            shown.read(cx).org().cloned(),
            Some(fabrikam.clone()),
            "the picked org is shown"
        );
    });

    open_menu(&mut visual, 0);
    visual.update(|window, _| {
        let menu = window.within("popup-menu");
        assert_eq!(
            menu.find(0usize).label(),
            Some(fabrikam.name.as_str()),
            "the picked org is pinned first"
        );
        assert_eq!(
            menu.find(0usize).checked(),
            Some(true),
            "the picked org carries the checkmark"
        );
        assert_eq!(
            menu.find(2usize).label(),
            Some(home.name.as_str()),
            "the org shown before takes its place"
        );
    });
}

#[gpui_kit::test]
fn closing_the_shown_account_hands_the_tabs_to_the_survivor(cx: &mut TestAppContext) {
    let (accounts, homes) = tests::demo_accounts("account-tabs-close", cx);
    let mut visual = context(main_window(&homes[0], cx), cx);
    cx.update(|cx| loaded_accounts::set_account_tabs(true, cx));
    visual.run_until_parked();
    visual.simulate_resize(gpui_kit::size(gpui_kit::px(1280.), gpui_kit::px(800.)));
    std::thread::sleep(crate::views::splash::CONTENT_RISE * 2);
    assert_eq!(tab_count(&mut visual), 4, "every account takes a tab");

    cx.update(|cx| loaded_accounts::close_account(tests::slot("account-tabs-close-default"), cx));
    cx.run_until_parked();
    cx.update(|cx| assert_eq!(accounts.read(cx).shown(cx), Some(homes[1].clone())));
    // The survivor's shell rises into place (`splash::CONTENT_RISE`, wall-clock timed).
    std::thread::sleep(crate::views::splash::CONTENT_RISE * 2);
    for _ in 0..5 {
        visual.update(|window, cx| window.render_frame(cx));
    }
    assert_eq!(tab_count(&mut visual), 3, "the survivor keeps its tab");

    let survivor_home = orgs_of(&homes[1], cx)
        .into_iter()
        .find(|org| !org.guest)
        .expect("the survivor's home org");
    open_menu(&mut visual, 0);
    visual.update(|window, _| {
        let menu = window.within("popup-menu");
        assert_eq!(
            menu.find(0usize).label(),
            Some(survivor_home.name.as_str()),
            "the menu re-rendered for the survivor"
        );
        assert_eq!(
            menu.find(0usize).checked(),
            Some(true),
            "the survivor's shown org is checked"
        );
        assert!(
            menu.try_find(4usize).is_none(),
            "the menu holds no row of the closed account"
        );
    });
}

#[gpui_kit::test]
fn closing_the_shown_account_while_its_dropdown_is_open(cx: &mut TestAppContext) {
    let (accounts, homes) = tests::demo_accounts("account-tabs-close-open", cx);
    let mut visual = context(main_window(&homes[0], cx), cx);
    cx.update(|cx| loaded_accounts::set_account_tabs(true, cx));
    visual.run_until_parked();
    visual.simulate_resize(gpui_kit::size(gpui_kit::px(1280.), gpui_kit::px(800.)));
    std::thread::sleep(crate::views::splash::CONTENT_RISE * 2);
    assert_eq!(tab_count(&mut visual), 4, "every account takes a tab");

    // The account closes while its own dropdown stands open: the deferred close runs under
    // the popover, and neither may panic.
    open_menu(&mut visual, 0);
    cx.update(|cx| {
        loaded_accounts::close_account(tests::slot("account-tabs-close-open-default"), cx)
    });
    cx.run_until_parked();
    cx.update(|cx| assert_eq!(accounts.read(cx).shown(cx), Some(homes[1].clone())));

    // The survivor's shell rises into place (`splash::CONTENT_RISE`, wall-clock timed).
    std::thread::sleep(crate::views::splash::CONTENT_RISE * 2);
    for _ in 0..5 {
        visual.update(|window, cx| window.render_frame(cx));
    }
    assert_eq!(
        tab_count(&mut visual),
        3,
        "the bar re-renders for the survivor"
    );
}

#[gpui_kit::test]
fn an_org_turned_off_while_shown_stays_listed_and_silent(cx: &mut TestAppContext) {
    let (_accounts, first, _second) = tests::two_accounts(cx);
    let mut visual = context(main_window(&first, cx), cx);
    cx.update(|cx| loaded_accounts::set_account_tabs(true, cx));
    let org = tests::guest(&first, cx);
    let slot = tests::slot(tests::FIRST);
    cx.update(|cx| loaded_accounts::show_org(slot.clone(), org.clone(), cx));
    cx.run_until_parked();
    cx.update(|cx| loaded_accounts::set_org_active(slot.clone(), org.clone(), false, cx));
    cx.run_until_parked();

    // No toast and no badge comes from the org that is off, shown before or not.
    let center = toast_center(cx);
    let toasts = |cx: &mut TestAppContext| center.read_with(cx, |center, _| center.open_toasts());
    let before = toasts(cx);
    let message = crate::org_watch::OrgMessage {
        org: org.clone(),
        conversation_id: format!("19:{}@thread.v2", org.id),
        message_id: org.id.clone(),
        chat_title: "Fabrikam".to_owned(),
        sender_name: "Mara Lindqvist".to_owned(),
        preview: "Hello".to_owned(),
        direct: true,
    };
    cx.update(|cx| {
        first.update(cx, |_, cx| {
            cx.emit(crate::app_state::AppEvent::OrgMessage(message))
        })
    });
    cx.run_until_parked();
    assert_eq!(toasts(cx), before, "an org that is off sends no toast");

    std::thread::sleep(crate::views::splash::CONTENT_RISE * 2);
    open_menu(&mut visual, 0);
    visual.update(|window, _| {
        let menu = window.within("popup-menu");
        assert_eq!(
            menu.find(4usize).label(),
            Some(org.name.as_str()),
            "the org turned off while it was shown is listed"
        );
        assert_eq!(
            menu.find(4usize).checked(),
            Some(false),
            "it is greyed and unchecked"
        );
    });
    assert_eq!(org.id, state::demo::DEMO_FABRIKAM_ORG, "demo order");
    assert!(
        visual.debug_bounds(FABRIKAM_MENU_BADGE).is_none(),
        "an org that is off badges nothing"
    );
}

#[gpui_kit::test]
fn a_toast_from_a_hidden_account_switches_the_tab_and_selects_its_org(cx: &mut TestAppContext) {
    let (accounts, first, second) = tests::two_accounts(cx);
    let mut visual = context(main_window(&first, cx), cx);
    cx.update(|cx| loaded_accounts::set_account_tabs(true, cx));
    visual.run_until_parked();
    std::thread::sleep(crate::views::splash::CONTENT_RISE * 2);
    cx.update(|cx| {
        assert_eq!(
            accounts.read(cx).shown(cx),
            Some(first.clone()),
            "the first account starts shown"
        );
    });

    // A message in a guest org of the hidden account: its toast names the org, so its click
    // must show that account in that org, and the tab bar must follow both.
    let org = tests::guest(&second, cx);
    let conversation = format!("19:{}@thread.v2", org.id);
    let message = crate::org_watch::OrgMessage {
        org: org.clone(),
        conversation_id: conversation.clone(),
        message_id: org.id.clone(),
        chat_title: "Fabrikam".to_owned(),
        sender_name: "Mara Lindqvist".to_owned(),
        preview: "Hello".to_owned(),
        direct: true,
    };
    cx.update(|cx| {
        second.update(cx, |_, cx| {
            cx.emit(crate::app_state::AppEvent::OrgMessage(message))
        })
    });
    cx.run_until_parked();
    let center = toast_center(cx);
    let toast = cx.update(|cx| {
        center
            .read(cx)
            .open_toast_ids()
            .into_iter()
            .find(|id| {
                center
                    .read(cx)
                    .model(*id)
                    .is_some_and(|toast| toast.conversation_id == conversation)
            })
            .expect("the hidden account's org message shows a toast")
    });

    cx.update(|cx| center.update(cx, |center, cx| center.activate(toast, cx)));
    cx.run_until_parked();
    cx.update(|cx| {
        let rows = loaded_accounts::rows(cx);
        assert!(
            rows[1].shown && !rows[0].shown,
            "the toast's account is shown"
        );
        // The org the toast names is shown: a guest org opens its own state, so the shown
        // state is that org's, not the account's home any more.
        let shown = accounts.read(cx).shown(cx).expect("an org is shown");
        assert_eq!(
            shown.read(cx).org().cloned(),
            Some(org.clone()),
            "the toast's org is the one shown"
        );
        assert!(
            shown != first && shown != second,
            "the toast's org shows in the hidden account's own org state"
        );
    });

    // The tab bar followed: the second tab is the active one now, so it owns the org
    // dropdown, and it pins the toast's org. A bar that stayed on the first account would
    // leave the second tab without a dropdown and the menu would never open.
    open_menu(&mut visual, 1);
    visual.update(|window, _| {
        let menu = window.within("popup-menu");
        assert_eq!(
            menu.find(0usize).label(),
            Some(org.name.as_str()),
            "the toast's org is pinned first in the dropdown"
        );
        assert_eq!(
            menu.find(0usize).checked(),
            Some(true),
            "the toast's org carries the checkmark"
        );
    });
}

#[gpui_kit::test]
fn an_account_with_a_single_org_shows_no_dropdown(cx: &mut TestAppContext) {
    let (_accounts, homes) = tests::demo_accounts("account-tabs-single-org", cx);
    let mut visual = context(main_window(&homes[0], cx), cx);
    cx.update(|cx| loaded_accounts::set_account_tabs(true, cx));
    // The Woodgrove demo account has its home org alone.
    cx.update(|cx| {
        assert_eq!(homes[2].read(cx).orgs.list.len(), 1, "demo order");
        loaded_accounts::show_account(tests::slot("demo-woodgrove"), cx);
    });
    cx.run_until_parked();
    std::thread::sleep(crate::views::splash::CONTENT_RISE * 2);

    click_tab(&mut visual, 2);
    for _ in 0..5 {
        visual.update(|window, cx| window.render_frame(cx));
    }
    assert!(
        visual.debug_bounds("popup-menu").is_none(),
        "a single-org account has no dropdown"
    );
}

#[gpui_kit::test]
fn the_expanded_tabs_show_the_module_icons_of_every_account(cx: &mut TestAppContext) {
    let (_accounts, first, _second) = tests::two_accounts(cx);
    let mut visual = context(main_window(&first, cx), cx);
    cx.update(|cx| {
        loaded_accounts::set_account_tabs(true, cx);
        loaded_accounts::set_expanded_tabs(true, cx);
    });
    visual.run_until_parked();
    assert_eq!(tab_count(&mut visual), 2);
    for index in 0..2 {
        assert!(
            visual
                .debug_bounds(module_selector(index, "chat"))
                .is_some(),
            "the expanded tab shows the module icon row"
        );
    }
    assert!(
        visual
            .debug_bounds(module_count_selector(1, "chat"))
            .is_some(),
        "the waiting account's unread chats count beside its chat icon"
    );
    for index in 0..2 {
        assert!(
            visual
                .debug_bounds(module_count_selector(index, "teams"))
                .is_none(),
            "teams has no count of its own: its unread is inside the chat count"
        );
    }
    let tab = tab_bounds(&mut visual, 0);
    assert!(
        (f32::from(tab.size.height) - 80.).abs() < 0.5,
        "the expanded tab is double height: {}",
        tab.size.height
    );
    let bar = visual
        .debug_bounds("shell/title-bar")
        .expect("the title bar is rendered");
    assert!(
        (f32::from(bar.size.height) - 96.).abs() < 0.5,
        "the expanded tabs grow the chrome: {}",
        bar.size.height
    );
    assert!(
        f32::from(tab.top()) >= f32::from(bar.top())
            && f32::from(tab.bottom()) <= f32::from(bar.bottom()),
        "the taller tab stays inside the taller chrome"
    );
}

#[gpui_kit::test]
fn the_expanded_tabs_keep_the_controls_inside_the_window(cx: &mut TestAppContext) {
    let (_accounts, homes) = tests::demo_accounts("account-tabs-demo", cx);
    let mut visual = context(main_window(&homes[0], cx), cx);
    cx.update(|cx| {
        loaded_accounts::set_account_tabs(true, cx);
        loaded_accounts::set_expanded_tabs(true, cx);
    });
    visual.run_until_parked();
    // At the default test width the search still fits between the tabs and the controls;
    // at 1280 the four expanded tabs take its room, like on a small screen.
    visual.simulate_resize(gpui_kit::size(gpui_kit::px(1280.), gpui_kit::px(800.)));
    assert_eq!(tab_count(&mut visual), 4, "one tab per demo account");
    let width = visual.update(|window, _| f32::from(window.viewport_size().width));
    let mut trailing = None;
    for _ in 0..3 {
        visual.update(|window, cx| window.render_frame(cx));
        for index in 0..4 {
            let tab = tab_bounds(&mut visual, index);
            assert!(
                f32::from(tab.size.width) <= 240. + 0.5,
                "the expanded tab {index} passes its cap: {tab:?}"
            );
        }
        trailing = visual.debug_bounds("shell/title-bar/trailing");
    }
    let trailing = trailing.expect("the controls stay visible beside the tabs");
    assert!(
        f32::from(trailing.right()) <= width,
        "the controls leave the window: {trailing:?}"
    );
    assert!(
        visual.debug_bounds("shell/title-bar/search").is_none(),
        "four expanded tabs take the search's room, so it hides"
    );
}

#[gpui_kit::test]
fn the_expanded_setting_switches_the_height_and_slim_mode_stays_as_it_was(cx: &mut TestAppContext) {
    let (_accounts, first, _second) = tests::two_accounts(cx);
    let mut visual = context(main_window(&first, cx), cx);
    cx.update(|cx| loaded_accounts::set_account_tabs(true, cx));
    visual.run_until_parked();
    let bar_height = |visual: &mut VisualTestContext| {
        f32::from(
            visual
                .debug_bounds("shell/title-bar")
                .expect("the title bar is rendered")
                .size
                .height,
        )
    };
    assert!(
        (bar_height(&mut visual) - 48.).abs() < 0.5,
        "slim keeps the 48 px chrome"
    );
    assert!(
        (f32::from(tab_bounds(&mut visual, 0).size.height) - 28.).abs() < 0.5,
        "slim keeps the slim tab"
    );
    assert!(
        visual.debug_bounds(module_selector(0, "chat")).is_none(),
        "slim shows no module icons"
    );

    cx.update(|cx| loaded_accounts::set_expanded_tabs(true, cx));
    visual.run_until_parked();
    assert!(
        (bar_height(&mut visual) - 96.).abs() < 0.5,
        "expanded grows the chrome"
    );

    cx.update(|cx| loaded_accounts::set_expanded_tabs(false, cx));
    visual.run_until_parked();
    assert!(
        (bar_height(&mut visual) - 48.).abs() < 0.5,
        "off again, the chrome is back to 48"
    );
    assert!(
        visual.debug_bounds(module_selector(0, "chat")).is_none(),
        "no module icons are left behind"
    );
}

#[gpui_kit::test]
fn a_tabs_label_never_paints_outside_its_tab(cx: &mut TestAppContext) {
    let (_accounts, homes) = tests::demo_accounts("label-overflow", cx);
    let mut visual = context(main_window(&homes[0], cx), cx);
    cx.update(|cx| loaded_accounts::set_account_tabs(true, cx));
    visual.run_until_parked();
    std::thread::sleep(crate::views::splash::CONTENT_RISE * 2);
    visual.simulate_resize(gpui_kit::size(gpui_kit::px(1280.), gpui_kit::px(800.)));
    settle(&mut visual, 4);
    assert_eq!(tab_count(&mut visual), 4, "one tab per demo account");
    for index in 0..4 {
        let tab = tab_bounds(&mut visual, index);
        let label = visual
            .debug_bounds(leaked(format!(
                "shell/title-bar/account-tabs/tab-{index}/label"
            )))
            .expect("the label is rendered");
        assert!(
            label.left() >= tab.left() && label.right() <= tab.right(),
            "the label of tab {index} paints outside its tab: \
             label {}..{} vs tab {}..{}",
            label.left(),
            label.right(),
            tab.left(),
            tab.right(),
        );
    }
}

#[gpui_kit::test]
fn crowded_account_tabs_shrink_to_icons_before_an_overflow_entry_appears(cx: &mut TestAppContext) {
    let (_accounts, homes) = tests::demo_accounts("account-tabs-crowded", cx);
    let mut visual = context(main_window(&homes[0], cx), cx);
    cx.update(|cx| loaded_accounts::set_account_tabs(true, cx));
    visual.run_until_parked();
    std::thread::sleep(crate::views::splash::CONTENT_RISE * 2);
    visual.simulate_resize(gpui_kit::size(gpui_kit::px(1280.), gpui_kit::px(800.)));
    settle(&mut visual, 4);
    assert_eq!(tab_count(&mut visual), 4, "one tab per demo account");
    for index in 0..4 {
        let width = f32::from(tab_bounds(&mut visual, index).size.width);
        assert!(width > 100., "the tab {index} is full at 1280: {width}");
    }

    // Narrow: the full tabs would run into the controls, so every tab shrinks to an icon —
    // before any overflow entry appears.
    visual.simulate_resize(gpui_kit::size(gpui_kit::px(640.), gpui_kit::px(800.)));
    settle(&mut visual, 8);
    assert_eq!(
        tab_count(&mut visual),
        4,
        "every account keeps its tab as an icon"
    );
    for index in 0..4 {
        let width = f32::from(tab_bounds(&mut visual, index).size.width);
        assert!(width < 60., "the tab {index} shrank to an icon: {width}");
    }
    assert!(
        visual.debug_bounds(OVERFLOW_TAG).is_none(),
        "no overflow entry while the icons fit"
    );
}

#[gpui_kit::test]
fn the_overflow_menu_lists_the_accounts_that_did_not_fit_with_their_unread(
    cx: &mut TestAppContext,
) {
    let (_accounts, homes) = tests::demo_accounts("account-tabs-behind", cx);
    let mut visual = context(main_window(&homes[0], cx), cx);
    cx.update(|cx| loaded_accounts::set_account_tabs(true, cx));
    visual.run_until_parked();
    std::thread::sleep(crate::views::splash::CONTENT_RISE * 2);
    visual.simulate_resize(gpui_kit::size(gpui_kit::px(1280.), gpui_kit::px(800.)));
    settle(&mut visual, 4);
    let unread = tab_unread(&mut visual);

    // Narrower still: the icons no longer fit either, so the last ones go behind a
    // "More accounts" entry. The shown account's tab stays.
    visual.simulate_resize(gpui_kit::size(gpui_kit::px(360.), gpui_kit::px(800.)));
    settle(&mut visual, 8);
    let kept = tab_count(&mut visual);
    assert!(
        kept >= 1 && kept < 4,
        "the narrow width keeps some tabs and hides the rest: {kept}"
    );
    let entry = visual
        .debug_bounds(OVERFLOW_TAG)
        .expect("the overflow entry shows");
    assert!(
        f32::from(entry.size.width) < 60.,
        "the entry is icon-sized: {entry:?}"
    );
    assert!(
        visual.debug_bounds(tab_selector(0)).is_some(),
        "the shown account's tab stays visible"
    );

    open_overflow_menu(&mut visual);
    let hidden = 4 - kept;
    // The labels the tabs carry, in tab order: the signed-in addresses, read from the state
    // so the mirror accounts' suffixed addresses come along.
    let labels: Vec<String> = cx.update(|cx| {
        loaded_accounts::rows(cx)
            .into_iter()
            .map(|row| row.label)
            .collect()
    });
    visual.update(|window, _| {
        let menu = window.within("popup-menu");
        assert!(
            menu.try_find(hidden).is_none(),
            "the menu lists exactly the accounts that did not fit"
        );
        for position in 0..hidden {
            let account = kept + position;
            assert_eq!(
                menu.find(position).label(),
                Some(labels[account].as_str()),
                "the menu's row {position} is the account behind the entry"
            );
        }
    });
    for position in 0..hidden {
        let account = kept + position;
        assert_eq!(
            visual.debug_bounds(overflow_menu_badge(position)).is_some(),
            unread[account],
            "the menu badges the account at {account} like its tab would"
        );
    }
    assert!(
        visual.debug_bounds(OVERFLOW_BADGE_TAG).is_some() == unread[kept..].iter().any(|&u| u),
        "the entry sums the unread of the accounts behind it"
    );
}

#[gpui_kit::test]
fn a_pick_in_the_overflow_menu_shows_its_account(cx: &mut TestAppContext) {
    let (accounts, homes) = tests::demo_accounts("tabs-overflow-pick", cx);
    let mut visual = context(main_window(&homes[0], cx), cx);
    cx.update(|cx| loaded_accounts::set_account_tabs(true, cx));
    visual.run_until_parked();
    std::thread::sleep(crate::views::splash::CONTENT_RISE * 2);
    visual.simulate_resize(gpui_kit::size(gpui_kit::px(360.), gpui_kit::px(800.)));
    settle(&mut visual, 8);
    let kept = tab_count(&mut visual);
    assert!(
        kept < 4,
        "the narrow width hides accounts behind the entry: {kept}"
    );
    let target = homes[kept].clone();

    open_overflow_menu(&mut visual);
    let row = visual
        .debug_bounds(leaked(gpui_kit::component::menu::selectors::item_selector(
            0,
        )))
        .expect("the overflow menu's first row");
    visual.simulate_click(row.center(), Default::default());
    cx.run_until_parked();
    cx.update(|cx| {
        assert_eq!(
            accounts.read(cx).shown(cx),
            Some(target.clone()),
            "the pick switches to the account behind the entry"
        );
        assert!(target.read(cx).shown, "the picked account is shown");
    });
}

#[gpui_kit::test]
fn toggling_the_expanded_tabs_on_mid_session_shows_the_module_icons(cx: &mut TestAppContext) {
    let (_accounts, first, _second) = tests::two_accounts(cx);
    let mut visual = context(main_window(&first, cx), cx);
    cx.update(|cx| loaded_accounts::set_account_tabs(true, cx));
    visual.run_until_parked();
    std::thread::sleep(crate::views::splash::CONTENT_RISE * 2);
    settle(&mut visual, 4);
    assert!(
        visual.debug_bounds(module_selector(0, "chat")).is_none(),
        "slim shows no module icons before the toggle"
    );

    cx.update(|cx| loaded_accounts::set_expanded_tabs(true, cx));
    visual.run_until_parked();
    settle(&mut visual, 6);
    assert!(
        (f32::from(tab_bounds(&mut visual, 0).size.height) - 80.).abs() < 0.5,
        "the toggle-on tab is an expanded tab, not a slim one in the tall chrome"
    );
    assert!(
        visual.debug_bounds(module_selector(0, "chat")).is_some(),
        "the mid-session toggle-on reaches the expanded tabs with their module icons"
    );
}

#[gpui_kit::test]
fn the_tabs_fold_to_icons_right_at_the_slim_budget_boundary(cx: &mut TestAppContext) {
    let (_accounts, homes) = tests::demo_accounts("tabs-fold-boundary", cx);
    let mut visual = context(main_window(&homes[0], cx), cx);
    cx.update(|cx| loaded_accounts::set_account_tabs(true, cx));
    visual.run_until_parked();
    std::thread::sleep(crate::views::splash::CONTENT_RISE * 2);
    visual.simulate_resize(gpui_kit::size(gpui_kit::px(1280.), gpui_kit::px(800.)));
    settle(&mut visual, 4);
    // The four demo labels are long, so every slim tab clamps to the 160 px cap and the slim
    // row takes 4 * 160 + 3 * 4 gaps: 652 px. The row gets the window minus the bar's leading,
    // the test shell's trailing (the search is expanded here) and the two 12 px row gaps:
    // 311 px, so the SlimFull → Icons threshold sits at exactly 963. Pin the ladder one pixel
    // either side of it, where an off-by-one flips the whole row.
    visual.simulate_resize(gpui_kit::size(gpui_kit::px(963.), gpui_kit::px(800.)));
    settle(&mut visual, 8);
    assert_eq!(tab_count(&mut visual), 4, "every account keeps its tab");
    let width = f32::from(tab_bounds(&mut visual, 0).size.width);
    assert!(
        (width - 160.).abs() < 0.5,
        "at 963 the slim tabs still fit: {width}"
    );
    assert!(
        visual.debug_bounds(OVERFLOW_TAG).is_none(),
        "no entry while the slim tabs fit"
    );

    visual.simulate_resize(gpui_kit::size(gpui_kit::px(962.), gpui_kit::px(800.)));
    settle(&mut visual, 8);
    assert_eq!(tab_count(&mut visual), 4, "every account keeps its tab");
    let width = f32::from(tab_bounds(&mut visual, 0).size.width);
    assert!(width < 60., "at 962 the slim tabs no longer fit: {width}");
    assert!(
        visual.debug_bounds(OVERFLOW_TAG).is_none(),
        "the icons fit without an entry"
    );

    visual.simulate_resize(gpui_kit::size(gpui_kit::px(900.), gpui_kit::px(800.)));
    settle(&mut visual, 8);
    assert_eq!(tab_count(&mut visual), 4, "every account keeps its tab");
    let width = f32::from(tab_bounds(&mut visual, 0).size.width);
    assert!(width < 60., "at 900 the slim tabs no longer fit: {width}");
    assert!(
        visual.debug_bounds(OVERFLOW_TAG).is_none(),
        "the icons fit without an entry"
    );
}
