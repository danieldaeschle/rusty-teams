//! Naming a tag and picking who is in it.

use std::collections::HashSet;

use app_ui_kit::spoken::read_news;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::dialog::{Dialog, DialogFooter};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::{Disableable as _, WindowExt as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use state::manage_team_tags::TagPeople;
use teams_core::{TagChange, TeamTag};

use super::avatar::person_avatar;
use crate::app_state::AppState;
use crate::i18n::{tr, tr_with};
use crate::manage_team::{MembersLoad, TeamMember, member_groups};
use crate::theme;

const DIALOG_WIDTH: f32 = 440.;
const LIST_HEIGHT: f32 = 260.;
const PERSON_HEIGHT: f32 = 40.;
const AVATAR_SIZE: f32 = 28.;

enum Purpose {
    Create,
    Rename(TeamTag),
    AddPeople(TeamTag),
}

struct TagForm {
    app: Entity<AppState>,
    purpose: Purpose,
    name: Entity<InputState>,
    search: Entity<InputState>,
    /// Who can be picked: the members of the team who are not in the tag yet.
    people: Vec<TeamMember>,
    picked: HashSet<String>,
    _subscriptions: [Subscription; 2],
}

pub(super) fn open_create_tag(app: &Entity<AppState>, window: &mut Window, cx: &mut App) {
    open(app, Purpose::Create, window, cx);
}

pub(super) fn open_rename_tag(
    app: &Entity<AppState>,
    tag: &TeamTag,
    window: &mut Window,
    cx: &mut App,
) {
    open(app, Purpose::Rename(tag.clone()), window, cx);
}

pub(super) fn open_add_to_tag(
    app: &Entity<AppState>,
    tag: &TeamTag,
    window: &mut Window,
    cx: &mut App,
) {
    // So the dialog leaves out who is in the tag already.
    app.update(cx, |state, cx| state.load_tag_people(&tag.tag_id, cx));
    open(app, Purpose::AddPeople(tag.clone()), window, cx);
}

fn open(app: &Entity<AppState>, purpose: Purpose, window: &mut Window, cx: &mut App) {
    let (title, confirm) = match &purpose {
        Purpose::Create => (tr("team_page.create_tag"), tr("common.create")),
        Purpose::Rename(_) => (tr("team_page.rename_tag"), tr("common.save")),
        Purpose::AddPeople(tag) => (
            tr_with("team_page.add_to_tag_title", &[("tag", &tag.tag_name)]),
            tr("common.add"),
        ),
    };
    let app = app.clone();
    let form = cx.new(|cx| TagForm::new(app, purpose, window, cx));
    let shown = form.clone();
    window.open_dialog(cx, move |dialog: Dialog, _, cx| {
        let sent = shown.clone();
        let footer = DialogFooter::new()
            .child(
                Button::new("tag-cancel")
                    .label(tr("common.cancel"))
                    .on_click(|_, window, cx| window.close_dialog(cx)),
            )
            .child(
                Button::new("tag-confirm")
                    .debug_selector(|| "tag-dialog/confirm".into())
                    .primary()
                    .label(confirm.clone())
                    .disabled(shown.read(cx).change(cx).is_none())
                    .on_click(move |_, window, cx| {
                        if sent.update(cx, |form, cx| form.submit(cx)) {
                            window.close_dialog(cx);
                        }
                    }),
            );
        dialog
            .title(title.clone())
            .w(px(DIALOG_WIDTH))
            .child(shown.clone())
            .footer(footer)
            // Enter in a field sends the form when it is complete, and never closes it.
            .on_ok(|_, _, _| false)
    });
    window.defer(cx, move |window, cx| {
        form.update(cx, |form, cx| {
            let first = match form.purpose {
                Purpose::AddPeople(_) => &form.search,
                Purpose::Create | Purpose::Rename(_) => &form.name,
            };
            first.update(cx, |input, cx| input.focus(window, cx));
        });
    });
}

impl TagForm {
    fn new(
        app: Entity<AppState>,
        purpose: Purpose,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let before = match &purpose {
            Purpose::Rename(tag) => tag.tag_name.clone(),
            Purpose::Create | Purpose::AddPeople(_) => String::new(),
        };
        let name = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(tr("team_page.tag_name"))
                .default_value(before)
        });
        let search = cx
            .new(|cx| InputState::new(window, cx).placeholder(tr("team_page.search_placeholder")));
        let subscriptions = [
            cx.subscribe_in(&name, window, |form, _, event, window, cx| {
                if matches!(event, InputEvent::PressEnter { .. }) && form.submit(cx) {
                    window.close_dialog(cx);
                }
                cx.notify();
            }),
            cx.subscribe(&search, |_, _, _: &InputEvent, cx| cx.notify()),
        ];
        let members = match app.read(cx).manage_team.as_ref().map(|open| &open.members) {
            Some(MembersLoad::Loaded(members)) => members.clone(),
            _ => Vec::new(),
        };
        TagForm {
            app,
            purpose,
            name,
            search,
            people: members,
            picked: HashSet::new(),
            _subscriptions: subscriptions,
        }
    }

    /// Who is in the tag already. An error says why that is not known.
    fn already_in<'a>(&self, cx: &'a App) -> Result<HashSet<&'a str>, &'static str> {
        let Purpose::AddPeople(tag) = &self.purpose else {
            return Ok(HashSet::new());
        };
        let open = self.app.read(cx).manage_team.as_ref();
        match open.and_then(|open| open.tag_people.get(&tag.tag_id)) {
            Some(TagPeople::Loaded(people)) => {
                Ok(people.iter().map(|(id, _)| id.as_str()).collect())
            }
            Some(TagPeople::Failed) => Err("state.team.members_failed"),
            Some(TagPeople::Loading) | None => Err("team_page.loading"),
        }
    }

    fn tags<'a>(&self, cx: &'a App) -> Vec<&'a TeamTag> {
        let open = self.app.read(cx).manage_team.as_ref();
        open.map(|open| open.sorted_tags("")).unwrap_or_default()
    }

    fn name_taken(&self, cx: &App) -> bool {
        let own = match &self.purpose {
            Purpose::Create => None,
            Purpose::Rename(tag) => Some(&tag.tag_id),
            Purpose::AddPeople(_) => return false,
        };
        let name = self.name.read(cx).value().trim().to_lowercase();
        self.tags(cx)
            .iter()
            .any(|tag| Some(&tag.tag_id) != own && tag.tag_name.to_lowercase() == name)
    }

    fn toggle(&mut self, user_id: &str, cx: &mut Context<Self>) {
        if !self.picked.remove(user_id) {
            self.picked.insert(user_id.to_owned());
        }
        cx.notify();
    }

    /// `None` as long as something is missing.
    fn change(&self, cx: &App) -> Option<TagChange> {
        if self.name_taken(cx) {
            return None;
        }
        let name = self.name.read(cx).value().trim().to_owned();
        let already_in = self.already_in(cx).ok()?;
        let mut people: Vec<String> = self
            .picked
            .iter()
            .filter(|user_id| !already_in.contains(user_id.as_str()))
            .cloned()
            .collect();
        people.sort_unstable();
        match &self.purpose {
            Purpose::Create => (!name.is_empty() && !people.is_empty())
                .then_some(TagChange::Create { name, people }),
            Purpose::Rename(tag) => {
                (!name.is_empty() && name != tag.tag_name).then(|| TagChange::Rename {
                    tag_id: tag.tag_id.clone(),
                    // It moves on with every change, also with one made since the dialog opened.
                    version: self
                        .tags(cx)
                        .iter()
                        .find(|known| known.tag_id == tag.tag_id)
                        .and_then(|known| known.version)
                        .or(tag.version)
                        .unwrap_or_default(),
                    name,
                })
            }
            Purpose::AddPeople(tag) => (!people.is_empty()).then(|| TagChange::AddPeople {
                tag_id: tag.tag_id.clone(),
                tag_name: tag.tag_name.clone(),
                people,
            }),
        }
    }

    fn submit(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(change) = self.change(cx) else {
            return false;
        };
        self.app
            .update(cx, |state, cx| state.change_tag(change, cx));
        true
    }

    fn person(&self, member: &TeamMember, cx: &Context<Self>) -> Option<AnyElement> {
        let user_id = member.user_id.clone()?;
        let checked = user_id.clone();
        let picked = self.picked.contains(&user_id);
        let selector = format!("tag-dialog/person/{}", member.name);
        let directory = &self.app.read(cx).directory;
        Some(
            h_flex()
                .id(SharedString::from(format!("tag-person-{user_id}")))
                .debug_selector(move || selector)
                .w_full()
                .h(px(PERSON_HEIGHT))
                .flex_none()
                .px(px(8.))
                .gap(px(10.))
                .items_center()
                .rounded(px(6.))
                .cursor_pointer()
                .hover(|row| row.bg(theme::row_hover()))
                .child(
                    Checkbox::new(SharedString::from(format!("tag-check-{user_id}")))
                        .checked(picked)
                        .accessibility_label(member.name.clone())
                        .on_click(cx.listener(move |form, _, _, cx| {
                            // Not the row as well.
                            cx.stop_propagation();
                            form.toggle(&checked, cx)
                        })),
                )
                .child(div().flex_none().size(px(AVATAR_SIZE)).child(person_avatar(
                    directory,
                    Some(&user_id),
                    &member.name,
                    AVATAR_SIZE,
                )))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_size(theme::text_body())
                        .text_color(theme::text())
                        .child(member.name.clone()),
                )
                .on_click(cx.listener(move |form, _, _, cx| form.toggle(&user_id, cx)))
                .into_any_element(),
        )
    }
}

fn hint(text: String) -> Stateful<Div> {
    read_news("tag-hint", text)
        .text_size(theme::text_small())
        .text_color(theme::text_muted())
}

impl Render for TagForm {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let names = !matches!(self.purpose, Purpose::AddPeople(_));
        let picks = !matches!(self.purpose, Purpose::Rename(_));
        let query = self.search.read(cx).value().to_string();
        let groups = member_groups(&self.people, &query);
        let mut found: Vec<&TeamMember> = groups.owners.into_iter().chain(groups.others).collect();
        found.sort_by_cached_key(|member| store::name_sort_key(&member.name));
        let rows: Vec<AnyElement> = match self.already_in(cx) {
            Ok(already_in) => found
                .into_iter()
                .filter(|member| {
                    let user_id = member.user_id.as_deref();
                    user_id.is_none_or(|user_id| !already_in.contains(user_id))
                })
                .filter_map(|member| self.person(member, cx))
                .collect(),
            Err(reason) => vec![hint(tr(reason)).into_any_element()],
        };
        v_flex()
            .debug_selector(|| "tag-dialog".into())
            .gap(px(12.))
            .when(names, |form| form.child(Input::new(&self.name)))
            .when(self.name_taken(cx), |form| {
                form.child(hint(tr("state.tags.name_taken")).text_color(theme::red_soft()))
            })
            .when(picks, |form| {
                form.child(Input::new(&self.search)).child(
                    v_flex()
                        .id("tag-dialog-people")
                        .h(px(LIST_HEIGHT))
                        .overflow_y_scrollbar()
                        .children(rows),
                )
            })
    }
}
