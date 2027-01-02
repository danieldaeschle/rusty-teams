//! What a screen reader is told on the page of a team and on "Join a team".

use std::time::Duration;

use gpui_kit::AccessibleAction::{Click, Collapse, Expand};
use gpui_kit::{Entity, TestAppContext, VisualTestContext};
use serde_json::Value;
use state::app_state::AppState;
use state::join_teams::{JoinStep, TeamsLoad};
use state::manage_team_channels::DeletedLoad;
use state::manage_team_requests::RequestsLoad;
use state::manage_team_settings::SettingsLoad;
use state::manage_team_tags::{TagsLoad, TeamPageTab};
use store::SidebarTeam;

use super::button_speech_tests::mute_controls;
use super::chat_list_speech_tests::{change, node, nodes, offers, press, spoken_texts};
use super::message_speech_tests::opened;
use crate::app_state::Selection;
use crate::i18n::locale_test_lock;
use crate::layout_guard::frames::collect;
use crate::manage_team::{ManageTeam, MembersLoad};

const CHAT: &str = "demo-chat-release";

/// A team whose channels the demo user may delete and restore.
fn own_team(state: &AppState) -> &SidebarTeam {
    let mut teams = state.sidebar.teams.iter();
    teams
        .find(|team| team.rights.delete_channel)
        .expect("a team")
}

fn team_page(cx: &mut TestAppContext, tab: TeamPageTab) -> (VisualTestContext, Entity<AppState>) {
    let (mut visual, app) = opened(cx, Selection::Chat(CHAT.into()), 1280.);
    change(&mut visual, &app, |state, cx| {
        let team_id = own_team(state).team.id.clone();
        state.open_manage_team(&team_id, cx);
        state.show_team_tab(tab, cx);
    });
    assert_eq!(mute_controls(&mut visual), Vec::<Value>::new());
    (visual, app)
}

fn change_page(
    visual: &mut VisualTestContext,
    app: &Entity<AppState>,
    edit: impl FnOnce(&mut ManageTeam),
) {
    change(visual, app, |state, cx| {
        edit(state.manage_team.as_mut().expect("the page is open"));
        cx.notify();
    });
}

/// The time after which news of the page isn't there any more.
fn wait_for_news_to_end(visual: &mut VisualTestContext) {
    visual.executor().advance_clock(Duration::from_secs(5));
    collect(visual, None);
}

fn says(visual: &mut VisualTestContext, text: &str) -> bool {
    spoken_texts(visual).iter().any(|spoken| spoken == text)
}

#[gpui_kit::test]
fn the_tabs_of_a_team_are_tabs(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, app) = team_page(cx, TeamPageTab::Members);
    let name = app.read_with(&visual, |state, _| own_team(state).team.name.clone());
    node(&mut visual, "Heading", &name);
    assert_eq!(node(&mut visual, "Tab", "Members")["selected"], true);
    assert_eq!(node(&mut visual, "Tab", "Channels")["selected"], false);

    press(&mut visual, "Channels", Click);
    assert_eq!(node(&mut visual, "Tab", "Channels")["selected"], true);
    assert!(offers(
        &node(&mut visual, "Button", "Open in browser"),
        "Click"
    ));
    let back = nodes(&mut visual, "Button", "Back");
    assert_eq!(back.len(), 2, "of the window and of the page");
    assert!(back.iter().any(|button| offers(button, "Click")));
}

#[gpui_kit::test]
fn the_members_are_read_with_their_role(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, app) = team_page(cx, TeamPageTab::Members);
    let member = app.read_with(&visual, |state, _| {
        let page = state.manage_team.as_ref().expect("the page is open");
        let MembersLoad::Loaded(members) = &page.members else {
            panic!("the demo has members");
        };
        let changeable = members.iter().find(|member| !member.owner && !member.guest);
        changeable.expect("a member").clone()
    });
    let email = member.email.clone().unwrap_or_default();
    assert!(says(&mut visual, &format!("{}, {email}", member.name)));
    node(&mut visual, "Button", &format!("{}: Member", member.name));
    node(&mut visual, "Button", &format!("Remove {}", member.name));

    // Someone who may not change the roles reads them.
    change_page(&mut visual, &app, |page| {
        if let MembersLoad::Loaded(members) = &mut page.members {
            members.iter_mut().for_each(|member| member.owner = false);
        }
    });
    let read_only = format!("{}, Member, {email}", member.name);
    assert!(says(&mut visual, &read_only));

    let list = "Members and guests: ";
    for (action, open) in [
        (Collapse, false),
        (Collapse, false),
        (Expand, true),
        (Click, false),
    ] {
        let label = node(&mut visual, "Button", list)["label"].clone();
        press(&mut visual, label.as_str().unwrap(), action);
        assert_eq!(node(&mut visual, "Button", list)["expanded"], open);
        assert_eq!(says(&mut visual, &read_only), open);
    }
}

#[gpui_kit::test]
fn a_page_without_a_list_says_why(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, app) = team_page(cx, TeamPageTab::Members);
    change_page(&mut visual, &app, |page| {
        page.members = MembersLoad::Loading
    });
    assert!(says(&mut visual, "Loading members..."));
    change_page(&mut visual, &app, |page| {
        page.members = MembersLoad::Failed("No answer".into())
    });
    assert!(says(&mut visual, "No answer"));

    let failed = "Something went wrong. Please try again.";
    change_page(&mut visual, &app, |page| {
        page.members = MembersLoad::Loaded(Vec::new())
    });
    assert!(says(&mut visual, "We couldn't find any matches."));

    for (tab, reason) in [
        (TeamPageTab::Channels, None),
        (TeamPageTab::Settings, None),
        (
            TeamPageTab::Tags,
            Some("Couldn't load the tags. Try again later."),
        ),
        (
            TeamPageTab::PendingRequests,
            Some("Something went wrong and we couldn't load join requests."),
        ),
    ] {
        change(&mut visual, &app, |state, cx| state.show_team_tab(tab, cx));
        change_page(&mut visual, &app, |page| {
            page.channels.deleted = DeletedLoad::Failed;
            page.settings.load = SettingsLoad::Failed;
            page.tags = TagsLoad::Failed;
            page.requests.load = RequestsLoad::Failed;
        });
        let reason = reason.unwrap_or(failed);
        let spoken = spoken_texts(&mut visual);
        assert!(
            spoken.iter().any(|text| text == reason),
            "{tab:?}: {spoken:?}"
        );
    }
}

#[gpui_kit::test]
fn the_channels_are_buttons_and_the_deleted_ones_come_back(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, app) = team_page(cx, TeamPageTab::Channels);
    node(&mut visual, "Heading", "Active (");
    node(&mut visual, "Heading", "Deleted (1)");
    assert!(says(&mut visual, "Hackathon"));
    press(&mut visual, "Restore: Hackathon", Click);
    press(&mut visual, "Restore", Click);
    node(&mut visual, "Heading", "Deleted (0)");

    let (id, name) = app.read_with(&visual, |state, _| {
        let channel = &own_team(state).channels[0];
        (channel.id.clone(), channel.name.clone())
    });
    press(&mut visual, &name, Click);
    app.read_with(&visual, |state, _| {
        assert_eq!(state.selection, Some(Selection::Channel(id)))
    });
}

#[gpui_kit::test]
fn an_answer_to_a_join_request_is_said_with_the_name(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, app) = team_page(cx, TeamPageTab::PendingRequests);
    let me = app.read_with(&visual, |state, _| {
        let RequestsLoad::Loaded(people) = &state.manage_team.as_ref().unwrap().requests.load
        else {
            panic!("the demo has requests");
        };
        people[0].sponsors[0].clone()
    });
    let nora = format!("Nora Feldmann, Data Analyst, Hamburg, Requested by: {me}");
    assert!(says(&mut visual, &nora));

    press(&mut visual, "Accept: Nora Feldmann", Click);
    assert!(says(
        &mut visual,
        "Nora Feldmann: You accepted the request."
    ));

    change(&mut visual, &app, |state, cx| {
        state.answer_all_join_requests(false, cx)
    });
    let spoken = spoken_texts(&mut visual);
    let denied = "2 people: You denied the request.".to_owned();
    assert!(spoken.contains(&denied), "{spoken:?}");
    let answers = spoken
        .iter()
        .filter(|text| *text == "You denied the request.");
    assert_eq!(answers.count(), 2, "in the rows");
}

#[gpui_kit::test]
fn the_settings_of_an_archived_team_are_read_as_off(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, app) = team_page(cx, TeamPageTab::Settings);
    node(&mut visual, "Heading", "Member permissions");
    assert_ne!(
        node(&mut visual, "CheckBox", "Add and remove apps")["disabled"],
        true
    );
    change_page(&mut visual, &app, |team| team.archived = true);
    assert_eq!(
        node(&mut visual, "CheckBox", "Add and remove apps")["disabled"],
        true
    );
}

#[gpui_kit::test]
fn a_new_team_code_is_said(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, _) = team_page(cx, TeamPageTab::Settings);
    let has_code = nodes(&mut visual, "Button", "Team code: Remove").len() == 1;
    if has_code {
        press(&mut visual, "Team code: Remove", Click);
        assert!(says(&mut visual, "Team code: Removed"));
    }
    press(&mut visual, "Team code: Generate", Click);
    assert!(says(&mut visual, "p4w8zt3"));
    assert!(says(&mut visual, "Team code: p4w8zt3"));
    wait_for_news_to_end(&mut visual);
    assert!(!says(&mut visual, "Team code: p4w8zt3"));
    node(&mut visual, "Button", "Team code: Reset");
}

#[gpui_kit::test]
fn a_tag_opens_beside_its_menu(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, app) = team_page(cx, TeamPageTab::Tags);
    let tag = app.read_with(&visual, |state, _| {
        state.manage_team.as_ref().unwrap().sorted_tags("")[0]
            .tag_name
            .clone()
    });
    let label = |visual: &mut VisualTestContext| {
        node(visual, "Button", &format!("{tag}, "))["label"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    for (action, open) in [(Expand, true), (Collapse, false), (Click, true)] {
        let name = label(&mut visual);
        press(&mut visual, &name, action);
        let row = node(&mut visual, "Button", &format!("{tag}, "));
        assert_eq!(row["expanded"], open, "{row}");
    }
    assert!(!nodes(&mut visual, "Button", "Remove ").is_empty());

    press(&mut visual, &format!("More options: {tag}"), Click);
    press(&mut visual, "Add people", Click);
    let boxes = nodes(&mut visual, "CheckBox", "");
    assert!(boxes.iter().all(|one| one["label"] != ""), "{boxes:?}");
    assert_eq!(mute_controls(&mut visual), Vec::<Value>::new());
}

#[gpui_kit::test]
fn a_team_is_joined_without_a_pointer(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, app) = opened(cx, Selection::Chat(CHAT.into()), 1280.);
    press(&mut visual, "Teams", Click);
    change(&mut visual, &app, |state, cx| state.open_join_teams(cx));
    assert_eq!(mute_controls(&mut visual), Vec::<Value>::new());
    assert_eq!(node(&mut visual, "Tab", "Teams for you")["selected"], true);
    let (group_id, name, count) = app.read_with(&visual, |state, _| {
        let TeamsLoad::Loaded(teams) = &state.join_teams.as_ref().unwrap().teams else {
            panic!("the demo has teams");
        };
        (
            teams[0].group_id.clone(),
            teams[0].name.clone(),
            teams.len(),
        )
    });
    assert!(says(&mut visual, &format!("Teams for you: {count}")));
    node(&mut visual, "Heading", &name);

    press(&mut visual, &format!("Join team: {name}"), Click);
    assert!(says(&mut visual, &format!("{name}: Joined")));
    wait_for_news_to_end(&mut visual);
    assert!(!says(&mut visual, &format!("{name}: Joined")));
    change(&mut visual, &app, |state, cx| {
        let open = state.join_teams.as_mut().unwrap();
        open.steps.insert(group_id, JoinStep::Failed);
        cx.notify();
    });
    assert!(!says(&mut visual, &format!("{name}: Joined")));
    assert!(says(
        &mut visual,
        "Something didn't work. Please try joining the team later."
    ));
}

/// Joining with a code opens the channel of the team, which closes the page.
#[gpui_kit::test]
fn a_joined_team_is_said_after_its_page_closed(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, app) = opened(cx, Selection::Chat(CHAT.into()), 1280.);
    let name = visual.update(|_, cx| {
        app.update(cx, |state, cx| {
            state.open_join_teams(cx);
            let TeamsLoad::Loaded(teams) = &state.join_teams.as_ref().unwrap().teams else {
                panic!("the demo has teams");
            };
            let team = teams[0].clone();
            state.join_public_team(&team.group_id, cx);
            let channel = own_team(state).channels[0].id.clone();
            state.select(Selection::Channel(channel), cx);
            assert!(state.join_teams.is_none());
            team.name
        })
    });
    collect(&mut visual, None);
    assert!(says(&mut visual, &format!("{name}: Joined")));
    wait_for_news_to_end(&mut visual);
    assert!(!says(&mut visual, &format!("{name}: Joined")));
}
