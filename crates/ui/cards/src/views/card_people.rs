//! People in a card, as Teams shows them: one with name, a group as pictures.

use std::cell::Cell;
use std::rc::Rc;

use app_ui_kit::spoken::SpokenControl as _;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{ElementExt as _, h_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use teams_core::{CardPeople, CardPerson, PROFILE_LINK_PREFIX};

use super::adaptive_card::CardContext;
use super::avatar::person_avatar;
use crate::app_state::AppHandle;
use crate::render::hooks::open_profile_link;
use crate::theme;

const PICTURE_SIZE: f32 = 32.;
const PICTURE_GAP: f32 = 8.;
const SET_GAP: f32 = 4.;

pub(super) fn people_view(shown: &CardPeople, id: &str, context: &CardContext) -> AnyElement {
    h_flex()
        .w_full()
        .flex_wrap()
        .gap(px(if shown.show_name {
            PICTURE_GAP
        } else {
            SET_GAP
        }))
        .children(
            shown.people.iter().enumerate().map(|(index, person)| {
                person_view(shown, person, format!("{id}-{index}"), context)
            }),
        )
        .into_any_element()
}

fn person_view(
    shown: &CardPeople,
    person: &CardPerson,
    id: String,
    context: &CardContext,
) -> Stateful<Div> {
    let directory = &context
        .cx
        .global::<AppHandle>()
        .0
        .read(context.cx)
        .directory;
    let name = person.name.clone();
    h_flex()
        .id(ElementId::Name(id.into()))
        .max_w(relative(1.))
        .gap(px(PICTURE_GAP))
        .when(shown.show_picture, |row| {
            row.child(person_avatar(
                directory,
                person.user_id.as_deref(),
                &person.name,
                PICTURE_SIZE,
            ))
        })
        .when(shown.show_name, |row| {
            row.child(
                div()
                    .min_w_0()
                    .truncate()
                    .text_size(theme::text_body())
                    .child(name.clone()),
            )
        })
        .when(!shown.show_name, |row| {
            row.tooltip(move |window, cx| Tooltip::new(name.clone()).build(window, cx))
        })
        .when_some(person.user_id.as_ref(), |row, user_id| {
            let link = Rc::new(format!("{PROFILE_LINK_PREFIX}{user_id}"));
            let place = Rc::new(Cell::new(Point::default()));
            let (requested, requested_at) = (link.clone(), place.clone());
            row.cursor_pointer()
                .button_named(person.name.clone())
                .on_click(move |event, _, cx| {
                    cx.stop_propagation();
                    open_profile_link(&link, event.position(), cx);
                })
                .on_prepaint(move |bounds, _, _| place.set(bounds.bottom_left()))
                .on_a11y_action(AccessibleAction::Click, move |_, _, cx| {
                    open_profile_link(&requested, requested_at.get(), cx);
                })
        })
}
