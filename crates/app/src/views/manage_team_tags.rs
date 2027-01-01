//! The tags on the page of a team.

use app_ui_kit::spoken::{SpokenControl as _, counted, joined, open_words, read_text};
use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::dialog::DialogFooter;
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::{Disableable as _, Sizable as _, WindowExt as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use state::manage_team_tags::{TagPeople, TagsLoad};
use teams_core::{TagChange, TeamTag};

use super::avatar::person_avatar;
use super::manage_team_page::{ManageTeamPage, no_match, notice};
use super::tag_dialog::{open_add_to_tag, open_rename_tag};
use super::widgets::icon;
use crate::app_state::AppState;
use crate::i18n::{tr, tr_with};
use crate::manage_team::{ManageTeam, MembersLoad};
use crate::theme;

const TAG_ROW_HEIGHT: f32 = 44.;
const PERSON_ROW_HEIGHT: f32 = 40.;
const PERSON_INDENT: f32 = 34.;
const AVATAR_SIZE: f32 = 28.;

pub(super) fn tags_body(
    app: &Entity<AppState>,
    team: &ManageTeam,
    query: &str,
    cx: &Context<ManageTeamPage>,
) -> Vec<AnyElement> {
    let text = match &team.tags {
        TagsLoad::Loading => tr("team_page.loading_tags"),
        TagsLoad::Off => tr("team_page.tags_off"),
        TagsLoad::Failed => tr("team_page.tags_failed"),
        TagsLoad::Loaded { team: tags, .. } if tags.tags.is_empty() => tr("team_page.no_tags"),
        TagsLoad::Loaded { .. } => {
            let tags = team.sorted_tags(query);
            if tags.is_empty() {
                let text = tr_with("team_page.no_tag_match", &[("query", query.trim())]);
                return vec![no_match(text).into_any_element()];
            } else {
                let me = app.read(cx).directory.me.as_ref();
                let may_change = team.may_change_tags(me.map(|me| me.user_id.as_str()));
                return tags
                    .into_iter()
                    .map(|tag| {
                        let open = team.open_tags.contains(&tag.tag_id);
                        v_flex()
                            .id(SharedString::from(format!(
                                "team-tag-section-{}",
                                tag.tag_id
                            )))
                            .w_full()
                            .child(tag_row(app, tag, open, may_change))
                            .when(open, |section| {
                                section.children(people_rows(app, team, tag, may_change, cx))
                            })
                            .into_any_element()
                    })
                    .collect();
            }
        }
    };
    vec![notice(text).into_any_element()]
}

pub(super) fn people_count(count: u32) -> String {
    let count = count.to_string();
    let key = if count == "1" {
        "team_page.tag_person"
    } else {
        "team_page.tag_people"
    };
    tr_with(key, &[("count", &count)])
}

fn tag_row(app: &Entity<AppState>, tag: &TeamTag, open: bool, may_change: bool) -> Stateful<Div> {
    let (tag_id, name) = (tag.tag_id.clone(), tag.tag_name.clone());
    let toggled = app.clone();
    let selector = format!("manage-team/tag/{name}");
    h_flex()
        .id(SharedString::from(format!("team-tag-{tag_id}")))
        .debug_selector(move || selector)
        .w_full()
        .h(px(TAG_ROW_HEIGHT))
        .flex_none()
        .px(px(8.))
        .gap(px(8.))
        .items_center()
        .rounded(px(8.))
        .cursor_pointer()
        .hover(|row| row.bg(theme::row_hover()))
        .child(icon(
            if open {
                IconName::ChevronDown
            } else {
                IconName::ChevronRight
            },
            14.,
            theme::text_muted(),
        ))
        .child(tag_name(app, tag, open))
        .when(may_change, |row| row.child(tag_menu(app, tag)))
        .on_click(move |_, _, cx| toggled.update(cx, |state, cx| state.toggle_tag(&tag_id, cx)))
}

fn tag_is_open(app: &Entity<AppState>, tag_id: &str, cx: &App) -> bool {
    let team = app.read(cx).manage_team.as_ref();
    team.is_some_and(|team| team.open_tags.contains(tag_id))
}

/// The button of the row for screen readers. The whole row can be clicked, but a button around
/// the menu would hide the menu from them.
fn tag_name(app: &Entity<AppState>, tag: &TeamTag, open: bool) -> Stateful<Div> {
    let (asked, asked_id) = (app.clone(), tag.tag_id.clone());
    let (toggled, tag_id) = (app.clone(), tag.tag_id.clone());
    let people = tag.member_count.map(people_count);
    let spoken = [
        tag.tag_name.clone(),
        people.clone().unwrap_or_default(),
        open_words(open),
    ];
    h_flex()
        .id("tag-name")
        .button_named(joined(spoken))
        .flex_1()
        .min_w_0()
        .gap(px(8.))
        .items_center()
        .child(
            div()
                .min_w_0()
                .truncate()
                .text_size(theme::text_body())
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(theme::text())
                .child(tag.tag_name.clone()),
        )
        .child(
            div()
                .flex_1()
                .text_size(theme::text_small())
                .text_color(theme::text_muted())
                .children(people),
        )
        .on_fold(
            open,
            move |cx| tag_is_open(&asked, &asked_id, cx),
            move |_, _, cx| {
                // Not the row as well.
                cx.stop_propagation();
                toggled.update(cx, |state, cx| state.toggle_tag(&tag_id, cx))
            },
        )
}

fn tag_menu(app: &Entity<AppState>, tag: &TeamTag) -> impl IntoElement + use<> {
    let (app, tag) = (app.clone(), tag.clone());
    let selector = format!("manage-team/tag-menu/{}", tag.tag_name);
    // The row opens and closes on a click.
    div()
        .debug_selector(move || selector)
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .child(
            Button::new(SharedString::from(format!("team-tag-menu-{}", tag.tag_id)))
                .ghost()
                .small()
                .icon(IconName::Ellipsis)
                .tooltip(tr("sidebar.more_options"))
                .accessibility_label(counted(&tr("sidebar.more_options"), &tag.tag_name))
                .dropdown_menu(move |menu, _, _| {
                    let item =
                        |label: &str, image: IconName| PopupMenuItem::new(tr(label)).icon(image);
                    let (add, rename, delete) = (
                        (app.clone(), tag.clone()),
                        (app.clone(), tag.clone()),
                        (app.clone(), tag.clone()),
                    );
                    menu.item(
                        item("team_page.add_to_tag", IconName::UserPlus).on_click(
                            move |_, window, cx| open_add_to_tag(&add.0, &add.1, window, cx),
                        ),
                    )
                    .item(item("team_page.rename_tag", IconName::Pencil).on_click(
                        move |_, window, cx| open_rename_tag(&rename.0, &rename.1, window, cx),
                    ))
                    .item(
                        item("team_page.delete_tag", IconName::Trash).on_click(
                            move |_, window, cx| {
                                confirm_delete_tag(&delete.0, &delete.1, window, cx)
                            },
                        ),
                    )
                }),
        )
}

fn confirm_delete_tag(app: &Entity<AppState>, tag: &TeamTag, window: &mut Window, cx: &mut App) {
    let (app, tag_id) = (app.clone(), tag.tag_id.clone());
    let title = tr_with("team_page.delete_tag_title", &[("tag", &tag.tag_name)]);
    window.open_alert_dialog(cx, move |alert, _, _| {
        let (app, tag_id) = (app.clone(), tag_id.clone());
        let cancel = Button::new("delete-tag-cancel")
            .label(tr("common.cancel"))
            .on_click(|_, window, cx| window.close_dialog(cx));
        let delete = Button::new("delete-tag-confirm")
            .debug_selector(|| "manage-team/delete-tag".into())
            .danger()
            .label(tr("common.delete"))
            .on_click(move |_, window, cx| {
                let tag_id = tag_id.clone();
                app.update(cx, |state, cx| {
                    state.change_tag(TagChange::Delete { tag_id }, cx)
                });
                window.close_dialog(cx);
            });
        alert
            .title(title.clone())
            .description(tr("team_page.delete_tag_text"))
            .footer(DialogFooter::new().child(cancel).child(delete))
            .on_ok(|_, _, _| false)
    });
}

fn people_rows(
    app: &Entity<AppState>,
    team: &ManageTeam,
    tag: &TeamTag,
    may_change: bool,
    cx: &Context<ManageTeamPage>,
) -> Vec<AnyElement> {
    let hint = |text: Stateful<Div>| {
        text.pl(px(PERSON_INDENT))
            .py(px(8.))
            .text_size(theme::text_label())
            .text_color(theme::text_muted())
            .into_any_element()
    };
    let people = match team.tag_people.get(&tag.tag_id) {
        Some(TagPeople::Loaded(people)) => people,
        Some(TagPeople::Failed) => {
            let spoken = counted(&tag.tag_name, tr("state.team.members_failed"));
            let failed = div().id("tag-people-notice").text_reading(spoken);
            let failed = failed.aria_live_polite();
            return vec![hint(failed.child(tr("state.team.members_failed")))];
        }
        Some(TagPeople::Loading) | None => {
            return vec![hint(read_text(
                "tag-people-notice",
                tr("team_page.loading"),
            ))];
        }
    };
    let members = match &team.members {
        MembersLoad::Loaded(members) => members.as_slice(),
        _ => &[],
    };
    let mut named: Vec<(&str, String)> = people
        .iter()
        .map(|(user_id, name)| {
            let member = members
                .iter()
                .find(|member| member.user_id.as_ref() == Some(user_id));
            let name = member.map(|member| member.name.clone()).or(name.clone());
            (
                user_id.as_str(),
                name.unwrap_or_else(|| tr("common.unknown")),
            )
        })
        .collect();
    named.sort_by_cached_key(|(_, name)| store::name_sort_key(name));
    // A failed reload leaves an older list on screen, the count comes with the tag.
    let last = tag
        .member_count
        .map_or(people.len() == 1, |count| count == 1);
    let state = app.read(cx);
    // Whether somebody is the last one is known when Teams answered.
    let waiting = state.changing_tags() || state.reading_tag(&tag.tag_id);
    let directory = &state.directory;
    named
        .into_iter()
        .map(|(user_id, name)| {
            h_flex()
                .w_full()
                .h(px(PERSON_ROW_HEIGHT))
                .flex_none()
                .pl(px(PERSON_INDENT))
                .pr(px(8.))
                .gap(px(10.))
                .items_center()
                .rounded(px(8.))
                .hover(|row| row.bg(theme::row_hover()))
                .child(div().flex_none().size(px(AVATAR_SIZE)).child(person_avatar(
                    directory,
                    Some(user_id),
                    &name,
                    AVATAR_SIZE,
                )))
                .child(
                    read_text(
                        SharedString::from(format!("tag-person-{user_id}")),
                        name.clone(),
                    )
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_size(theme::text_body())
                    .text_color(theme::text()),
                )
                .when(may_change, |row| {
                    row.child(remove_from_tag(app, tag, user_id, &name, last).disabled(waiting))
                })
                .into_any_element()
        })
        .collect()
}

/// Teams drops a tag with nobody in it, so the last person asks like deleting it.
fn remove_from_tag(
    app: &Entity<AppState>,
    tag: &TeamTag,
    user_id: &str,
    name: &str,
    last: bool,
) -> Button {
    let (app, tag, user_id) = (app.clone(), tag.clone(), user_id.to_owned());
    let selector = format!("manage-team/tag-remove/{name}");
    Button::new(SharedString::from(format!(
        "tag-remove-{}-{user_id}",
        tag.tag_id
    )))
    .debug_selector(move || selector)
    .ghost()
    .small()
    .icon(IconName::Close)
    .tooltip(tr_with("team_page.remove", &[("name", name)]))
    .on_click(move |_, window, cx| {
        if last {
            confirm_delete_tag(&app, &tag, window, cx);
            return;
        }
        let change = TagChange::RemovePeople {
            tag_id: tag.tag_id.clone(),
            people: vec![user_id.clone()],
        };
        app.update(cx, |state, cx| state.change_tag(change, cx));
    })
}
