//! The tags on the page of a team.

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
use super::manage_team_page::{ManageTeamPage, notice};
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
                tr_with("team_page.no_tag_match", &[("query", query.trim())])
            } else {
                let me = app.read(cx).directory.me.as_ref();
                let may_change = team.may_change_tags(me.map(|me| me.user_id.as_str()));
                return tags
                    .into_iter()
                    .map(|tag| {
                        let open = team.open_tags.contains(&tag.tag_id);
                        v_flex()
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

fn people_count(count: u32) -> String {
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
        .child(
            div()
                .min_w_0()
                .truncate()
                .text_size(theme::text_body())
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(theme::text())
                .child(name),
        )
        .child(
            div()
                .flex_1()
                .text_size(theme::text_small())
                .text_color(theme::text_muted())
                .children(tag.member_count.map(people_count)),
        )
        .when(may_change, |row| row.child(tag_menu(app, tag)))
        .on_click(move |_, _, cx| toggled.update(cx, |state, cx| state.toggle_tag(&tag_id, cx)))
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
    let hint = |key: &str| {
        div()
            .pl(px(PERSON_INDENT))
            .py(px(8.))
            .text_size(theme::text_label())
            .text_color(theme::text_muted())
            .child(tr(key))
            .into_any_element()
    };
    let people = match team.tag_people.get(&tag.tag_id) {
        Some(TagPeople::Loaded(people)) => people,
        Some(TagPeople::Failed) => return vec![hint("state.team.members_failed")],
        Some(TagPeople::Loading) | None => return vec![hint("team_page.loading")],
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
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_size(theme::text_body())
                        .text_color(theme::text())
                        .child(name.clone()),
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
