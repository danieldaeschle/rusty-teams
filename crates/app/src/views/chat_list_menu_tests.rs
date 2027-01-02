use std::collections::BTreeSet;

use gpui_kit::base::Root;
use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{
    Action as _, App, Entity, Modifiers, TestAppContext, VisualTestContext, Window, px, size,
};
use teams_core::ChatSection;

use crate::app_state::{AppEvent, AppState};
use crate::layout_guard::frames::{collect, menu_rows, mount};
use crate::settings_section::SettingsSection;
use crate::views::shell::AppShell;
use crate::views::shell::rail_flyout::{RAIL_FLYOUT_TAG, SHOW_APPS_TAG};
use crate::views::shortcuts::{
    OpenCalendar, OpenChannelsTab, OpenChatFilter, OpenSettings, ShowShortcuts,
};

const MARK_ALL_READ: &str = "shift-escape";
const COLLAPSE_ALL: &str = "alt-q";
const CLOUD_PICKER: &str = "composer/cloud-picker";

fn shell(cx: &mut TestAppContext) -> (VisualTestContext, Entity<AppState>) {
    let (visual, app) = asking_shell(cx);
    app.read_with(&visual, |state, _| {
        let skip = "sidebar.mark_all_read.dont_ask";
        state.store.set_meta(skip, "1").unwrap();
    });
    (visual, app)
}

fn asking_shell(cx: &mut TestAppContext) -> (VisualTestContext, Entity<AppState>) {
    let (handle, app) = mount(cx);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.simulate_resize(size(px(1280.), px(800.)));
    collect(&mut visual, None);
    (visual, app)
}

fn press(visual: &mut VisualTestContext, keys: &str) {
    visual.simulate_keystrokes(keys);
    collect(visual, None);
}

pub(super) fn shell_view(window: &Window, cx: &App) -> Entity<AppShell> {
    let root = window.root::<Root>().flatten().expect("a mounted window");
    let shell = root.read(cx).view().clone().downcast::<AppShell>();
    shell.expect("the shell is the main view")
}

/// The main window does this when the focused element goes.
pub(super) fn focus_shell(visual: &mut VisualTestContext) {
    visual.update(|window, cx| {
        shell_view(window, cx).update(cx, |shell, cx| shell.restore_focus(window, cx));
    });
}

fn unread_chats(visual: &VisualTestContext, app: &Entity<AppState>) -> usize {
    app.read_with(visual, |state, _| {
        let chats = &state.sidebar.chats;
        chats.iter().filter(|chat| chat.unread).count()
    })
}

fn unread_channels(visual: &VisualTestContext, app: &Entity<AppState>) -> usize {
    app.read_with(visual, |state, _| {
        let channels = state.sidebar.teams.iter().flat_map(|team| &team.channels);
        channels.filter(|channel| channel.unread).count()
    })
}

/// Favorite channels sit in a chat folder, so they are part of the chat list.
fn unread_channels_outside_folders(visual: &VisualTestContext, app: &Entity<AppState>) -> usize {
    app.read_with(visual, |state, _| {
        let folders = &state.directory.folders;
        let channels = state.sidebar.teams.iter().flat_map(|team| &team.channels);
        channels
            .filter(|channel| channel.unread)
            .filter(|channel| {
                folders
                    .iter()
                    .all(|folder| !folder.conversation_ids.contains(&channel.id))
            })
            .count()
    })
}

fn collapsed_sections(visual: &VisualTestContext, app: &Entity<AppState>) -> usize {
    app.read_with(visual, |state, _| state.collapsed.len())
}

fn stored_collapsed_teams(visual: &VisualTestContext, app: &Entity<AppState>) -> BTreeSet<String> {
    let stored = app.read_with(visual, |state, _| {
        state.store.meta("sidebar_collapsed_teams").unwrap()
    });
    stored.map_or_else(BTreeSet::new, |teams| serde_json::from_str(&teams).unwrap())
}

fn all_teams(visual: &VisualTestContext, app: &Entity<AppState>) -> BTreeSet<String> {
    app.read_with(visual, |state, _| {
        let teams = state.sidebar.teams.iter();
        teams.map(|entry| entry.team.id.clone()).collect()
    })
}

fn open_menu(visual: &mut VisualTestContext, button: &'static str) -> Vec<String> {
    visual.update(|window, cx| {
        window.render_frame(cx);
        window.click(button, cx);
    });
    collect(visual, None);
    let rows = menu_rows(visual);
    visual.update(|window, cx| {
        window.render_frame(cx);
        let menu = window.within("popup-menu");
        rows.iter()
            .filter_map(|row| menu.find(row.index).label().map(str::to_owned))
            .collect()
    })
}

fn choose(visual: &mut VisualTestContext, label: &str) {
    let rows = menu_rows(visual);
    visual.update(|window, cx| {
        let mut menu = window.within("popup-menu");
        let row = rows
            .iter()
            .find(|row| menu.find(row.index).label() == Some(label))
            .expect("the menu has this item");
        menu.click(row.index, cx);
    });
    collect(visual, None);
}

#[gpui_kit::test]
fn marking_everything_read_asks_first(cx: &mut TestAppContext) {
    let (mut visual, app) = asking_shell(cx);
    assert!(unread_chats(&visual, &app) > 0);
    press(&mut visual, MARK_ALL_READ);
    assert!(unread_chats(&visual, &app) > 0);
    let confirm = visual
        .debug_bounds("mark-all-read-confirm")
        .expect("the question");
    visual.simulate_click(confirm.center(), Modifiers::default());
    collect(&mut visual, None);
    assert_eq!(unread_chats(&visual, &app), 0);
}

#[gpui_kit::test]
fn the_chat_list_menu_holds_what_teams_has_there(cx: &mut TestAppContext) {
    let (mut visual, app) = shell(cx);
    assert_eq!(
        open_menu(&mut visual, "chat-list-more"),
        [
            "Mark all as read",
            "Collapse all sections",
            "Customize view"
        ]
    );
    let mut events = visual.events::<AppEvent, _>(&app);
    choose(&mut visual, "Customize view");
    let opened = std::iter::from_fn(|| events.try_recv().ok())
        .any(|event| matches!(event, AppEvent::Settings(SettingsSection::Chats)));
    assert!(opened);
}

#[gpui_kit::test]
fn the_chat_list_menu_marks_as_read_and_collapses(cx: &mut TestAppContext) {
    let (mut visual, app) = shell(cx);
    let collapsed = collapsed_sections(&visual, &app);
    open_menu(&mut visual, "chat-list-more");
    choose(&mut visual, "Mark all as read");
    assert_eq!(unread_chats(&visual, &app), 0);
    assert_eq!(collapsed_sections(&visual, &app), collapsed);
    open_menu(&mut visual, "chat-list-more");
    choose(&mut visual, "Collapse all sections");
    assert!(collapsed_sections(&visual, &app) > collapsed);
}

#[gpui_kit::test]
fn collapse_all_switches_to_expand_all_when_all_sections_are_collapsed(cx: &mut TestAppContext) {
    let (mut visual, app) = shell(cx);
    let initial_collapsed = collapsed_sections(&visual, &app);
    assert_eq!(
        open_menu(&mut visual, "chat-list-more"),
        [
            "Mark all as read",
            "Collapse all sections",
            "Customize view"
        ]
    );
    choose(&mut visual, "Collapse all sections");
    assert!(collapsed_sections(&visual, &app) > initial_collapsed);
    assert_eq!(
        open_menu(&mut visual, "chat-list-more"),
        ["Mark all as read", "Expand all sections", "Customize view"]
    );
    choose(&mut visual, "Expand all sections");
    assert_eq!(collapsed_sections(&visual, &app), 0);
    assert_eq!(
        open_menu(&mut visual, "chat-list-more"),
        [
            "Mark all as read",
            "Collapse all sections",
            "Customize view"
        ]
    );
}

#[gpui_kit::test]
fn the_shortcuts_act_on_the_channel_list(cx: &mut TestAppContext) {
    let (mut visual, app) = shell(cx);
    visual.dispatch_action(OpenChannelsTab);
    collect(&mut visual, None);
    let (chats, collapsed) = (
        unread_chats(&visual, &app),
        collapsed_sections(&visual, &app),
    );
    press(&mut visual, MARK_ALL_READ);
    assert_eq!(unread_channels(&visual, &app), 0);
    assert_eq!(unread_chats(&visual, &app), chats);
    assert_ne!(
        stored_collapsed_teams(&visual, &app),
        all_teams(&visual, &app)
    );
    press(&mut visual, COLLAPSE_ALL);
    assert_eq!(
        stored_collapsed_teams(&visual, &app),
        all_teams(&visual, &app)
    );
    assert_eq!(collapsed_sections(&visual, &app), collapsed);
}

#[gpui_kit::test]
fn new_message_and_new_section_sit_next_to_new_chat(cx: &mut TestAppContext) {
    let (mut visual, app) = shell(cx);
    assert_eq!(
        open_menu(&mut visual, "chat-list-new-items"),
        ["New message", "New storyline post", "New section"]
    );
    choose(&mut visual, "New message");
    app.read_with(&visual, |state, _| assert!(state.new_chat));
}

#[gpui_kit::test]
fn a_new_storyline_post_is_offered_only_to_those_who_may_write_one(cx: &mut TestAppContext) {
    let (mut visual, app) = shell(cx);
    app.update(&mut visual, |state, _| {
        state.storyline_policy.allow_storyline_post = false;
    });
    assert_eq!(
        open_menu(&mut visual, "chat-list-new-items"),
        ["New message", "New section"]
    );
}

#[gpui_kit::test]
fn the_shortcuts_act_on_the_chat_list(cx: &mut TestAppContext) {
    let (mut visual, app) = shell(cx);
    let (channels, collapsed) = (
        unread_channels_outside_folders(&visual, &app),
        collapsed_sections(&visual, &app),
    );
    assert!(unread_chats(&visual, &app) > 0 && channels > 0);
    assert!(unread_channels(&visual, &app) > channels);
    press(&mut visual, MARK_ALL_READ);
    assert_eq!(unread_chats(&visual, &app), 0);
    assert_eq!(unread_channels(&visual, &app), channels);
    press(&mut visual, COLLAPSE_ALL);
    assert!(collapsed_sections(&visual, &app) > collapsed);
}

#[gpui_kit::test]
fn the_shortcuts_cover_the_channels_of_a_combined_list(cx: &mut TestAppContext) {
    let (mut visual, app) = shell(cx);
    app.update(&mut visual, |state, cx| {
        state.set_chat_section(ChatSection::CombinedView, true, cx)
    });
    collect(&mut visual, None);
    press(&mut visual, MARK_ALL_READ);
    assert_eq!(unread_chats(&visual, &app), 0);
    assert_eq!(unread_channels(&visual, &app), 0);
    press(&mut visual, COLLAPSE_ALL);
    assert_eq!(
        stored_collapsed_teams(&visual, &app),
        all_teams(&visual, &app)
    );
}

#[gpui_kit::test]
fn combined_view_filter_keeps_collapse_all_when_teams_section_is_collapsed(
    cx: &mut TestAppContext,
) {
    let (mut visual, app) = shell(cx);
    app.update(&mut visual, |state, cx| {
        state.set_chat_section(ChatSection::CombinedView, true, cx)
    });
    collect(&mut visual, None);
    press(&mut visual, COLLAPSE_ALL);
    assert_eq!(
        open_menu(&mut visual, "chat-list-more"),
        [
            "Mark all as read",
            "Expand all sections",
            "Your teams and channels",
            "Customize view"
        ]
    );
    // Close the open menu, open the chat filter, and type a query so the Teams section
    // and matching teams are held open despite TEAMS_SECTION_ID being stored collapsed.
    press(&mut visual, "escape");
    visual.dispatch_action(OpenChatFilter);
    collect(&mut visual, None);
    visual.simulate_input("a");
    collect(&mut visual, None);
    assert_eq!(
        open_menu(&mut visual, "chat-list-more"),
        [
            "Mark all as read",
            "Collapse all sections",
            "Your teams and channels",
            "Customize view"
        ]
    );
}

#[gpui_kit::test]
fn an_open_dialog_keeps_the_shortcuts_from_the_list_behind_it(cx: &mut TestAppContext) {
    let (mut visual, app) = shell(cx);
    let (unread, collapsed) = (
        unread_chats(&visual, &app),
        collapsed_sections(&visual, &app),
    );
    for dialog in [OpenSettings.boxed_clone(), ShowShortcuts.boxed_clone()] {
        visual.update(|window, cx| window.dispatch_action(dialog, cx));
        collect(&mut visual, None);
        press(&mut visual, COLLAPSE_ALL);
        press(&mut visual, MARK_ALL_READ);
        assert_eq!(unread_chats(&visual, &app), unread);
        assert_eq!(collapsed_sections(&visual, &app), collapsed);
    }
}

fn click(visual: &mut VisualTestContext, tag: &'static str) {
    let bounds = visual.debug_bounds(tag).expect("the button is on screen");
    visual.simulate_click(bounds.center(), Modifiers::default());
    collect(visual, None);
}

#[gpui_kit::test]
fn an_open_menu_keeps_the_shortcuts_from_the_list(cx: &mut TestAppContext) {
    let (mut visual, app) = shell(cx);
    let (unread, collapsed) = (
        unread_chats(&visual, &app),
        collapsed_sections(&visual, &app),
    );
    open_menu(&mut visual, "chat-list-more");
    press(&mut visual, COLLAPSE_ALL);
    press(&mut visual, MARK_ALL_READ);
    assert_eq!(unread_chats(&visual, &app), unread);
    assert_eq!(collapsed_sections(&visual, &app), collapsed);
}

#[gpui_kit::test]
fn the_cloud_file_picker_keeps_the_shortcuts_from_the_list(cx: &mut TestAppContext) {
    let (mut visual, app) = shell(cx);
    let (unread, collapsed) = (
        unread_chats(&visual, &app),
        collapsed_sections(&visual, &app),
    );
    click(&mut visual, "composer/actions/attach");
    click(&mut visual, "composer/attach/cloud");
    assert!(visual.debug_bounds(CLOUD_PICKER).is_some());
    press(&mut visual, COLLAPSE_ALL);
    press(&mut visual, MARK_ALL_READ);
    assert!(visual.debug_bounds(CLOUD_PICKER).is_none());
    assert_eq!(unread_chats(&visual, &app), unread);
    assert_eq!(collapsed_sections(&visual, &app), collapsed);
}

#[gpui_kit::test]
fn a_file_picker_hidden_by_a_team_page_does_not_block_the_shortcuts(cx: &mut TestAppContext) {
    let (mut visual, app) = shell(cx);
    let team_id = all_teams(&visual, &app).pop_first().expect("a demo team");
    click(&mut visual, "composer/actions/attach");
    click(&mut visual, "composer/attach/cloud");
    app.update(&mut visual, |state, cx| {
        state.open_manage_team(&team_id, cx)
    });
    collect(&mut visual, None);
    focus_shell(&mut visual);
    press(&mut visual, MARK_ALL_READ);
    assert_eq!(unread_chats(&visual, &app), 0);
}

#[gpui_kit::test]
fn an_owner_changes_what_the_members_of_a_team_may_do(cx: &mut TestAppContext) {
    use state::manage_team_settings::SettingsLoad;
    use teams_core::{TeamPermission, TeamSettings};

    let (mut visual, app) = shell(cx);
    let team_id = all_teams(&visual, &app).pop_first().expect("a demo team");
    app.update(&mut visual, |state, cx| {
        state.open_manage_team(&team_id, cx)
    });
    collect(&mut visual, None);
    click(&mut visual, "manage-team/tab/settings");
    let settings = |visual: &VisualTestContext| -> TeamSettings {
        app.read_with(visual, |state, _| {
            match &state.manage_team.as_ref().unwrap().settings.load {
                SettingsLoad::Loaded(settings) => settings.clone(),
                other => panic!("no settings: {other:?}"),
            }
        })
    };
    assert!(settings(&visual).members_may(TeamPermission::CreatePrivateChannels));
    click(&mut visual, "manage-team/team_page.create_channels");
    let changed = settings(&visual);
    assert!(!changed.members_may(TeamPermission::CreateChannels));
    assert!(!changed.members_may(TeamPermission::CreatePrivateChannels));
    // Nothing happens while the setting it needs is off.
    click(&mut visual, "manage-team/team_page.create_private_channels");
    assert_eq!(settings(&visual), changed);
}

#[gpui_kit::test]
fn a_deleted_channel_of_a_team_is_restored(cx: &mut TestAppContext) {
    let (mut visual, app) = shell(cx);
    let team_id = all_teams(&visual, &app).pop_first().expect("a demo team");
    app.update(&mut visual, |state, cx| {
        state.open_manage_team(&team_id, cx)
    });
    collect(&mut visual, None);
    click(&mut visual, "manage-team/tab/channels");
    click(&mut visual, "manage-team/restore");
    click(&mut visual, "manage-team/restore-channel");
    assert!(visual.debug_bounds("manage-team/restore").is_none());
}

#[gpui_kit::test]
fn a_document_takes_the_place_of_the_chats_until_it_is_closed(cx: &mut TestAppContext) {
    const PAGE: &str = "shell/islands/main/document";
    let (mut visual, app) = shell(cx);
    let open = |visual: &mut VisualTestContext| {
        visual.update(|_, cx| {
            let url = "https://contoso.sharepoint.com/sites/Dev/plan.docx";
            state::documents::open_link_in_app(url, cx)
        });
        collect(visual, None);
        assert!(visual.debug_bounds(PAGE).is_some());
        assert!(visual.debug_bounds("shell/islands/sidebar").is_none());
    };
    open(&mut visual);
    click(&mut visual, "document-close");
    assert!(visual.debug_bounds(PAGE).is_none());
    assert!(visual.debug_bounds("composer/actions/attach").is_some());
    press(&mut visual, MARK_ALL_READ);
    assert_eq!(unread_chats(&visual, &app), 0, "the keys are back");
    open(&mut visual);
    visual.dispatch_action(OpenCalendar);
    collect(&mut visual, None);
    assert!(visual.debug_bounds(PAGE).is_none());
    assert!(app.read_with(&visual, |state, _| state.document.is_none()));
}

#[gpui_kit::test]
fn the_apps_over_a_narrow_window_keep_the_shortcuts_from_the_list(cx: &mut TestAppContext) {
    let (mut visual, app) = shell(cx);
    visual.simulate_resize(size(px(700.), px(800.)));
    collect(&mut visual, None);
    let (unread, collapsed) = (
        unread_chats(&visual, &app),
        collapsed_sections(&visual, &app),
    );
    click(&mut visual, SHOW_APPS_TAG);
    assert!(visual.debug_bounds(RAIL_FLYOUT_TAG).is_some());
    press(&mut visual, COLLAPSE_ALL);
    press(&mut visual, MARK_ALL_READ);
    assert_eq!(unread_chats(&visual, &app), unread);
    assert_eq!(collapsed_sections(&visual, &app), collapsed);
}

#[gpui_kit::test]
fn the_shortcuts_wait_for_a_chat_or_channel_list(cx: &mut TestAppContext) {
    let (mut visual, app) = shell(cx);
    let before = (
        unread_chats(&visual, &app),
        unread_channels(&visual, &app),
        collapsed_sections(&visual, &app),
    );
    visual.dispatch_action(OpenCalendar);
    collect(&mut visual, None);
    press(&mut visual, MARK_ALL_READ);
    press(&mut visual, COLLAPSE_ALL);
    let after = (
        unread_chats(&visual, &app),
        unread_channels(&visual, &app),
        collapsed_sections(&visual, &app),
    );
    assert_eq!(after, before);
}

#[gpui_kit::test]
fn a_read_only_app_marks_nothing_as_read(cx: &mut TestAppContext) {
    let (mut visual, app) = shell(cx);
    app.update(&mut visual, |state, _| state.mode.read_only = true);
    let before = unread_chats(&visual, &app);
    press(&mut visual, MARK_ALL_READ);
    assert_eq!(unread_chats(&visual, &app), before);
}

#[gpui_kit::test]
fn choosing_a_shared_channel_leaves_its_other_team_collapsed(cx: &mut TestAppContext) {
    let (mut visual, app) = shell(cx);
    visual.dispatch_action(OpenChannelsTab);
    collect(&mut visual, None);
    press(&mut visual, COLLAPSE_ALL);
    app.update(&mut visual, |state, cx| {
        state.select_channel_in_team("demo-channel-shared", "demo-team-1", cx);
    });
    collect(&mut visual, None);
    let mut collapsed = all_teams(&visual, &app);
    collapsed.remove("demo-team-1");
    assert_eq!(stored_collapsed_teams(&visual, &app), collapsed);
}
