use app_ui_kit::spoken::read_text;
use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::popover::{Popover, PopoverState};
use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::avatar::{person_avatar, with_presence};
use super::chat_members::{EDGE_PADDING, LIST_MAX_HEIGHT, POPUP_OFFSET, POPUP_WIDTH, list_heading};
use super::profile_card::opens_profile_on_avatar;
use super::widgets::icon;
use crate::app_state::AppState;
use crate::call::{Attendance, Attendee};
use crate::data::Directory;
use crate::i18n::tr;
use crate::theme;

pub const HEADER_CALL_PEOPLE_TAG: &str = "header-call-people";
pub const CALL_PEOPLE_POPUP: &str = "call-people-popup";
pub const CALL_PEOPLE_LIST: &str = "call-people-popup/list";

const ALL_FACES: usize = 3;
const FACE_SIZE: f32 = 20.;
const GLYPH_SIZE: f32 = 16.;
const ROW_HEIGHT: f32 = 36.;
const ROW_AVATAR: f32 = 24.;

/// How many faces the header shows, and how many people it only counts. Teams shows everyone up
/// to three people, and from the fourth on one face.
pub(super) fn call_faces(attendance: &Attendance) -> (usize, usize) {
    let faces = if attendance.count <= ALL_FACES {
        attendance.count
    } else {
        1
    };
    let faces = faces.min(attendance.people.len());
    (faces, attendance.count - faces)
}

/// The people in the running call. A click lists all of them, without joining.
pub(super) fn call_people_button(
    app: &Entity<AppState>,
    directory: &Directory,
    conversation_id: &str,
    attendance: &Attendance,
    height: f32,
    compact: bool,
) -> AnyElement {
    let (faces, more) = call_faces(attendance);
    let trigger = h_flex()
        .gap(px(4.))
        .items_center()
        .child(icon(IconName::AudioLines, GLYPH_SIZE, theme::accent()))
        .when(!compact, |row| {
            row.children(
                attendance
                    .people
                    .iter()
                    .take(faces)
                    .map(|person| face(directory, person, FACE_SIZE)),
            )
            .when(more > 0, |row| {
                row.child(
                    div()
                        .text_size(theme::text_label())
                        .text_color(theme::text())
                        .child(format!("+{more}")),
                )
            })
        });
    let app = app.clone();
    let conversation_id = conversation_id.to_owned();
    Popover::new("header-call-people-popover")
        .accessibility_label(tr("calls.model.in_this_call"))
        .anchor(Anchor::TopRight)
        .offset(px(POPUP_OFFSET))
        .p(px(0.))
        .trigger(
            Button::new(HEADER_CALL_PEOPLE_TAG)
                .ghost()
                .h(px(height))
                .px(px(8.))
                .tooltip(tr("members.view_in_call"))
                .accessibility_label(tr("members.view_in_call"))
                .debug_selector(|| HEADER_CALL_PEOPLE_TAG.into())
                .child(trigger),
        )
        .content(move |_, _, cx| people_panel(&app, &conversation_id, cx))
        .into_any_element()
}

fn face(directory: &Directory, person: &Attendee, size: f32) -> AnyElement {
    person_avatar(directory, person.user_id.as_deref(), &person.name, size)
}

fn people_panel(
    app: &Entity<AppState>,
    conversation_id: &str,
    cx: &mut Context<PopoverState>,
) -> AnyElement {
    let Some(attendance) = app.read(cx).running_call_attendance(conversation_id) else {
        return div().into_any_element();
    };
    app.update(cx, |state, cx| state.request_call_people(&attendance, cx));
    let state = app.read(cx);
    let people = &attendance.people;
    // Teams does not always name everyone it counts.
    let unnamed = attendance.count.saturating_sub(people.len());
    let list = v_flex()
        .id("call-people-list")
        .max_h(px(LIST_MAX_HEIGHT))
        .overflow_y_scroll()
        .py(px(4.))
        .child(list_heading(tr("calls.model.in_this_call")))
        .children(
            people
                .iter()
                .enumerate()
                .map(|(index, person)| person_row(app, &state.directory, index, person)),
        )
        .when(unnamed > 0, |list| {
            list.child(
                read_text("call-people-unnamed", format!("+{unnamed}"))
                    .flex()
                    .items_center()
                    .h(px(ROW_HEIGHT))
                    .flex_none()
                    .px(px(EDGE_PADDING))
                    .text_size(theme::text_body())
                    .text_color(theme::text_muted()),
            )
        })
        .debug_selector(|| CALL_PEOPLE_LIST.into());
    v_flex()
        .debug_selector(|| CALL_PEOPLE_POPUP.into())
        .w(px(POPUP_WIDTH))
        .child(list)
        .into_any_element()
}

fn person_row(
    app: &Entity<AppState>,
    directory: &Directory,
    index: usize,
    person: &Attendee,
) -> AnyElement {
    let user_id = person.user_id.as_deref();
    let avatar = face(directory, person, ROW_AVATAR);
    let avatar = match user_id {
        Some(id) => with_presence(
            avatar,
            directory.badge_presence_of(id),
            ROW_AVATAR,
            theme::popup(),
        )
        .into_any_element(),
        None => avatar,
    };
    h_flex()
        .debug_selector(move || format!("{CALL_PEOPLE_POPUP}/row-{index}"))
        .h(px(ROW_HEIGHT))
        .flex_none()
        .px(px(EDGE_PADDING))
        .gap(px(8.))
        .items_center()
        .child(
            opens_profile_on_avatar(
                div().id(("call-person-avatar", index)).flex_none(),
                app,
                user_id,
            )
            .child(avatar),
        )
        .child(
            read_text(("call-person-name", index), person.name.clone())
                .flex_1()
                .min_w_0()
                .truncate()
                .text_size(theme::text_body())
                .text_color(theme::text()),
        )
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::{Attendance, Attendee, call_faces};

    fn attendance(named: usize, count: usize) -> Attendance {
        Attendance {
            count,
            people: (0..named)
                .map(|index| Attendee {
                    user_id: None,
                    name: format!("Person {index}"),
                })
                .collect(),
            ..Default::default()
        }
    }

    #[test]
    fn a_small_call_shows_every_face_and_a_larger_one_counts_the_rest() {
        for (named, count, shown) in [
            (1, 1, (1, 0)),
            (3, 3, (3, 0)),
            (4, 4, (1, 3)),
            (11, 11, (1, 10)),
            // The live state names fewer people than it counts, or lags behind its own count.
            (2, 3, (2, 1)),
            (0, 5, (0, 5)),
            (3, 1, (1, 0)),
        ] {
            assert_eq!(call_faces(&attendance(named, count)), shown);
        }
    }
}
