use std::sync::Arc;

use calling::meeting::LiveAttendance;
use gpui_kit::component::{
    button::{Button, ButtonVariants as _},
    h_flex,
    popover::Popover,
    v_flex,
};
use gpui_kit::*;

use super::avatar::person_avatar;
use crate::{
    app_state::AppState,
    i18n::{tr, tr_with},
};

pub fn lobby_indicator(app: Entity<AppState>, attendance: Arc<LiveAttendance>) -> AnyElement {
    let label = tr_with(
        "calls.people.lobby_count",
        &[("count", &attendance.lobby.count.to_string())],
    );
    let text = div().min_w_0().truncate().child(label.clone());
    if attendance.lobby.people.is_empty() {
        return text.into_any_element();
    }
    let button = Button::new("banner-lobby-button")
        .ghost()
        .compact()
        .h(px(28.))
        .accessibility_label(label.clone())
        .child(text);
    list_popover("banner-lobby", app, attendance, button, label, true)
}

pub fn people_popover(
    id: &'static str,
    app: Entity<AppState>,
    attendance: Arc<LiveAttendance>,
    button: Button,
) -> AnyElement {
    list_popover(
        id,
        app,
        attendance,
        button,
        tr("calls.prejoin.in_meeting"),
        false,
    )
}

fn list_popover(
    id: &'static str,
    app: Entity<AppState>,
    attendance: Arc<LiveAttendance>,
    button: Button,
    title: String,
    lobby: bool,
) -> AnyElement {
    Popover::new(id)
        .anchor(Anchor::TopRight)
        .offset(px(6.))
        .trigger(button.tooltip(title.clone()))
        .content(move |_, _, cx| {
            let state = app.read(cx);
            let people = if lobby {
                &attendance.lobby.people
            } else {
                &attendance.people
            };
            v_flex()
                .w(px(250.))
                .gap(px(6.))
                .child(div().font_weight(FontWeight::SEMIBOLD).child(title.clone()))
                .child(
                    v_flex()
                        .id(if lobby {
                            "banner-lobby-list"
                        } else {
                            "prejoin-people-list"
                        })
                        .max_h(px(280.))
                        .overflow_y_scroll()
                        .children(people.iter().map(|person| {
                            h_flex()
                                .flex_none()
                                .py(px(4.))
                                .gap(px(8.))
                                .child(person_avatar(
                                    &state.directory,
                                    person.user_id.as_deref(),
                                    &person.name,
                                    28.,
                                ))
                                .child(
                                    div()
                                        .min_w_0()
                                        .flex_1()
                                        .truncate()
                                        .child(person.name.clone()),
                                )
                        })),
                )
        })
        .into_any_element()
}
