use gpui_kit::{
    Entity, KeyUpEvent, Keystroke, Modifiers, TestAppContext, VisualTestContext, point, px, size,
};
use state::manage_team_tags::{TagSetting, TagsLoad, TeamPageTab};

use crate::app_state::AppState;
use crate::layout_guard::frames::{collect, mount};
use crate::manage_team::{MembersLoad, TeamMember};

const CREATE: &str = "manage-team/create-tag";
const CONFIRM: &str = "tag-dialog/confirm";

fn tags_page(cx: &mut TestAppContext) -> (VisualTestContext, Entity<AppState>) {
    let (handle, app) = mount(cx);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.simulate_resize(size(px(1280.), px(800.)));
    app.update(&mut visual, |state, cx| {
        let team_id = state.sidebar.teams[0].team.id.clone();
        state.open_manage_tags(&team_id, cx);
    });
    collect(&mut visual, None);
    (visual, app)
}

fn click(visual: &mut VisualTestContext, tag: String) {
    let tag: &'static str = tag.leak();
    let bounds = visual.debug_bounds(tag);
    let bounds = bounds.unwrap_or_else(|| panic!("{tag} is on screen"));
    // At the left, where a row has its check box.
    let at = point(bounds.left() + px(16.), bounds.center().y);
    visual.simulate_click(at, Modifiers::default());
    collect(visual, None);
}

fn tags(visual: &VisualTestContext, app: &Entity<AppState>) -> Vec<(String, Option<u32>)> {
    app.read_with(visual, |state, _| {
        let page = state.manage_team.as_ref().expect("the page is open");
        page.sorted_tags("")
            .iter()
            .map(|tag| (tag.tag_name.clone(), tag.member_count))
            .collect()
    })
}

fn member(visual: &VisualTestContext, app: &Entity<AppState>, index: usize) -> TeamMember {
    app.read_with(visual, |state, _| {
        match &state
            .manage_team
            .as_ref()
            .expect("the page is open")
            .members
        {
            MembersLoad::Loaded(members) => members[index].clone(),
            _ => panic!("the demo has members"),
        }
    })
}

#[gpui_kit::test]
fn a_tag_is_created_with_a_name_and_people(cx: &mut TestAppContext) {
    let (mut visual, app) = tags_page(cx);
    let before = tags(&visual, &app).len();
    let person = member(&visual, &app, 2).name;
    click(&mut visual, CREATE.into());
    visual.simulate_input("Ops");
    visual.simulate_keystrokes("enter");
    collect(&mut visual, None);
    assert_eq!(tags(&visual, &app).len(), before, "a tag needs people");
    assert!(visual.debug_bounds("tag-dialog").is_some());
    click(&mut visual, format!("tag-dialog/person/{person}"));
    click(&mut visual, CONFIRM.into());
    assert!(visual.debug_bounds("tag-dialog").is_none());
    assert!(tags(&visual, &app).contains(&("Ops".into(), Some(1))));
    assert!(visual.debug_bounds("manage-team/tag/Ops").is_some());
}

#[gpui_kit::test]
fn an_owner_chooses_who_changes_the_tags(cx: &mut TestAppContext) {
    let (mut visual, app) = tags_page(cx);
    // Every section of the page is on screen.
    visual.simulate_resize(size(px(1280.), px(1600.)));
    app.update(&mut visual, |state, cx| {
        state.show_team_tab(TeamPageTab::Settings, cx)
    });
    collect(&mut visual, None);
    let shown = |visual: &VisualTestContext| {
        app.read_with(visual, |state, _| {
            let page = state.manage_team.as_ref().expect("the page is open");
            let settings = page.tag_settings().expect("the demo has them");
            [TagSetting::MembersManage, TagSetting::Automatic].map(|setting| setting.read(settings))
        })
    };
    assert_eq!(shown(&visual), [true, false]);
    click(&mut visual, "manage-team/team_page.manage_tags".into());
    assert_eq!(shown(&visual), [false, false]);
    click(&mut visual, "manage-team/team_page.automatic_tags".into());
    assert_eq!(shown(&visual), [false, true]);
}

#[gpui_kit::test]
fn people_are_picked_with_the_keyboard(cx: &mut TestAppContext) {
    let (mut visual, app) = tags_page(cx);
    click(&mut visual, CREATE.into());
    visual.simulate_input("Ops");
    // Over the search to the first person.
    visual.simulate_keystrokes("tab tab space");
    // The key press alone has no release.
    let keystroke = Keystroke::parse("space").expect("a key");
    visual.simulate_event(KeyUpEvent { keystroke });
    collect(&mut visual, None);
    click(&mut visual, CONFIRM.into());
    assert!(tags(&visual, &app).contains(&("Ops".into(), Some(1))));
}

#[gpui_kit::test]
fn a_name_is_only_used_once(cx: &mut TestAppContext) {
    let (mut visual, app) = tags_page(cx);
    let before = tags(&visual, &app);
    let person = member(&visual, &app, 2).name;
    click(&mut visual, CREATE.into());
    visual.simulate_input("design");
    click(&mut visual, format!("tag-dialog/person/{person}"));
    click(&mut visual, CONFIRM.into());
    assert!(visual.debug_bounds("tag-dialog").is_some());
    assert_eq!(tags(&visual, &app), before);
}

#[gpui_kit::test]
fn a_page_opened_again_starts_with_closed_tags(cx: &mut TestAppContext) {
    let (mut visual, app) = tags_page(cx);
    let remove: &str = format!("manage-team/tag-remove/{}", member(&visual, &app, 3).name).leak();
    click(&mut visual, "manage-team/tag/On call".into());
    assert!(visual.debug_bounds(remove).is_some());
    app.update(&mut visual, |state, cx| {
        let team_id = state.sidebar.teams[0].team.id.clone();
        state.open_manage_tags(&team_id, cx);
    });
    collect(&mut visual, None);
    assert!(visual.debug_bounds(remove).is_none());
    click(&mut visual, "manage-team/tag/On call".into());
    assert!(visual.debug_bounds(remove).is_some());
}

#[gpui_kit::test]
fn a_tag_opens_to_its_people_and_the_last_one_asks_first(cx: &mut TestAppContext) {
    let (mut visual, app) = tags_page(cx);
    // Who is in "On call" in the demo.
    let people = [3, 4].map(|index| member(&visual, &app, index).name);
    let remove = people.map(|name| format!("manage-team/tag-remove/{name}"));
    click(&mut visual, "manage-team/tag/On call".into());
    click(&mut visual, remove[0].clone());
    assert!(tags(&visual, &app).contains(&("On call".into(), Some(1))));
    click(&mut visual, remove[1].clone());
    assert!(tags(&visual, &app).contains(&("On call".into(), Some(1))));
    click(&mut visual, "manage-team/delete-tag".into());
    assert!(
        !tags(&visual, &app)
            .iter()
            .any(|(name, _)| name == "On call")
    );
}

#[gpui_kit::test]
fn who_may_not_change_tags_only_sees_them(cx: &mut TestAppContext) {
    let (mut visual, app) = tags_page(cx);
    app.update(&mut visual, |state, cx| {
        let me = state.directory.me.as_ref().map(|me| me.user_id.clone());
        let page = state.manage_team.as_mut().expect("the page is open");
        assert!(matches!(page.tags, TagsLoad::Loaded { .. }));
        let MembersLoad::Loaded(members) = &mut page.members else {
            panic!("the demo has members");
        };
        for member in members.iter_mut().filter(|member| member.user_id == me) {
            member.guest = true;
        }
        cx.notify();
    });
    collect(&mut visual, None);
    assert!(visual.debug_bounds("manage-team/tag/Design").is_some());
    assert!(visual.debug_bounds("manage-team/tag-menu/Design").is_none());
    assert!(visual.debug_bounds(CREATE).is_none());
}
