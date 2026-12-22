use crate::i18n::tr;
use chatsvc::{Reply, ResponseType};
use gpui_kit::component::menu::{PopupMenu, PopupMenuItem};
use gpui_kit::*;

use crate::CalendarState;

fn rsvp_menu_item(
    state: &Entity<CalendarState>,
    event_key: &str,
    label: String,
    reply: Reply,
    chosen: bool,
) -> PopupMenuItem {
    let state = state.clone();
    let event_key = event_key.to_owned();
    PopupMenuItem::new(label)
        .checked(chosen)
        .on_click(move |_, _, cx| {
            state.update(cx, |state, cx| {
                state.respond_to_event(&event_key, reply, "", cx)
            });
        })
}

pub(crate) fn rsvp_menu(
    menu: PopupMenu,
    state: &Entity<CalendarState>,
    key: &str,
    response: ResponseType,
    send_response: bool,
) -> PopupMenu {
    let toggle_state = state.clone();
    menu.item(rsvp_menu_item(
        state,
        key,
        tr("calendar.peek.accept"),
        Reply::Accept,
        response == ResponseType::Accepted,
    ))
    .item(rsvp_menu_item(
        state,
        key,
        tr("calendar.peek.tentative_action"),
        Reply::Tentative,
        response == ResponseType::Tentative,
    ))
    .item(rsvp_menu_item(
        state,
        key,
        tr("calendar.peek.decline"),
        Reply::Decline,
        response == ResponseType::Declined,
    ))
    .separator()
    .item(
        PopupMenuItem::new(tr("rsvp.send_response"))
            .checked(send_response)
            .on_click(move |_, _, cx| {
                toggle_state.update(cx, |state, cx| state.toggle_rsvp_send_response(cx));
            }),
    )
}
