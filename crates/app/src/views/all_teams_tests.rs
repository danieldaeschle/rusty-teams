use gpui_kit::{Entity, Modifiers, TestAppContext, VisualTestContext, px, size};

use crate::app_state::AppState;
use crate::i18n::locale_test_lock;
use crate::layout_guard::frames::{collect, mount};
use state::all_teams_tabs::InviteGroup;
use state::manage_team_tags::TeamPageTab;

const PAGE: &str = "shell/islands/main/all-teams";
const TEAMS: [&str; 4] = [
    "all-teams/Archive 2025",
    "all-teams/Operations",
    "all-teams/Platform",
    "all-teams/Product",
];

fn teams_page(cx: &mut TestAppContext) -> (VisualTestContext, Entity<AppState>) {
    cx.executor().allow_parking();
    cx.update(|cx| cx.set_reduce_motion(true));
    let (handle, app) = mount(cx);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.simulate_resize(size(px(1280.), px(900.)));
    app.update(&mut visual, |state, cx| state.open_all_teams(cx));
    collect(&mut visual, None);
    (visual, app)
}

fn click(visual: &mut VisualTestContext, tag: &'static str) {
    let bounds = visual.debug_bounds(tag);
    let bounds = bounds.unwrap_or_else(|| panic!("{tag} is on screen"));
    visual.simulate_click(bounds.center(), Modifiers::default());
    visual.run_until_parked();
    collect(visual, None);
}

/// The teams on screen, from top to bottom.
fn shown(visual: &mut VisualTestContext) -> Vec<&'static str> {
    let mut rows: Vec<_> = TEAMS
        .into_iter()
        .filter_map(|tag| visual.debug_bounds(tag).map(|at| (at.top(), &tag[10..])))
        .collect();
    rows.sort_by_key(|(top, _)| *top);
    rows.into_iter().map(|(_, name)| name).collect()
}

#[gpui_kit::test]
fn the_page_lists_searches_and_filters_all_teams(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, _) = teams_page(cx);
    let all = ["Archive 2025", "Operations", "Platform", "Product"];
    assert_eq!(shown(&mut visual), all);
    click(&mut visual, "all-teams-filter");
    assert_eq!(shown(&mut visual), ["Platform"]);
    click(&mut visual, "all-teams-filter-all");
    assert_eq!(shown(&mut visual), all);

    click(&mut visual, "all-teams-sort");
    visual.simulate_keystrokes("down down enter");
    collect(&mut visual, None);
    let reversed: Vec<_> = all.into_iter().rev().collect();
    assert_eq!(shown(&mut visual), reversed);

    click(&mut visual, "all-teams-search");
    visual.simulate_input("prod");
    collect(&mut visual, None);
    assert_eq!(shown(&mut visual), ["Product"]);
}

#[gpui_kit::test]
fn a_team_opens_its_channels_and_back_returns_to_the_list(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, app) = teams_page(cx);
    click(&mut visual, "all-teams/Platform");
    app.read_with(&visual, |state, _| {
        let open = state.manage_team.as_ref().expect("the page of the team");
        assert_eq!(open.team_name, "Platform");
        assert_eq!(open.tab, TeamPageTab::Channels);
    });
    assert!(visual.debug_bounds(PAGE).is_none());
    visual.simulate_keystrokes("alt-left");
    collect(&mut visual, None);
    assert!(visual.debug_bounds(PAGE).is_some());
    visual.simulate_keystrokes("alt-left");
    collect(&mut visual, None);
    assert!(visual.debug_bounds(PAGE).is_none());
    app.read_with(&visual, |state, _| {
        assert!(state.all_teams.is_none() && state.manage_team.is_none())
    });
}

#[gpui_kit::test]
fn an_invite_to_a_shared_channel_is_accepted_for_an_own_team(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, app) = teams_page(cx);
    click(&mut visual, "all-teams/tab/invites");
    assert!(shown(&mut visual).is_empty());
    click(&mut visual, "accept/Launch planning");
    click(&mut visual, "share-channel-team-0");
    click(&mut visual, "share-channel-confirm");
    assert!(visual.debug_bounds("accept/Launch planning").is_none());
    app.read_with(&visual, |state, _| {
        let open = state.all_teams.as_ref().expect("the page");
        let waiting = open.invites_in(InviteGroup::OwnerApproval);
        let names: Vec<_> = waiting.iter().map(|invite| &invite.channel_name).collect();
        assert_eq!(names[0], "Launch planning");
        assert_eq!(waiting[0].team_name.as_deref(), Some("Platform"));
    });

    click(&mut visual, "decline/Design reviews");
    let row = visual.debug_bounds("all-teams-invite/Design reviews");
    assert!(row.is_some(), "it says that it was declined");
    assert!(visual.debug_bounds("accept/Design reviews").is_none());
    click(&mut visual, "remove/Brand assets");
    let row = visual.debug_bounds("all-teams-invite/Brand assets");
    assert!(row.is_none());
}

#[gpui_kit::test]
fn the_analytics_change_with_the_days_and_open_a_team(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, app) = teams_page(cx);
    click(&mut visual, "all-teams/tab/analytics");
    let days = |visual: &VisualTestContext| {
        app.read_with(visual, |state, _| {
            let activity = state
                .all_teams
                .as_ref()
                .and_then(|open| open.activity.loaded());
            activity.expect("the numbers").teams[0].daily_users.len()
        })
    };
    assert_eq!(days(&visual), 7);
    click(&mut visual, "all-teams-range");
    visual.simulate_keystrokes("down down enter");
    collect(&mut visual, None);
    assert_eq!(days(&visual), 30);
    click(&mut visual, "all-teams-activity/Product");
    app.read_with(&visual, |state, _| {
        assert_eq!(state.manage_team.as_ref().unwrap().team_name, "Product")
    });
}
