//! What a message has to know about the keyboard: whether it has it, and how to take it.

use std::rc::Rc;

use app_ui_kit::key_stops::StopArea;
use gpui_kit::base::FocusTrapElement as _;
use gpui_kit::base::actions::Confirm;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

pub const MESSAGE_RING_TAG: &str = "conversation/message-with-keys";

pub struct MessageKeys {
    pub has_keys: bool,
    pub ring: Option<AnyElement>,
    /// The keys go on from a message that was pressed with the mouse.
    pub go_to: Rc<dyn Fn(&mut App)>,
    /// Set while the user is in the message, with the keyboard on its links, files and reactions.
    pub inside: Option<InsideKeys>,
}

type Leave = Rc<dyn Fn(&mut Window, &mut App)>;

/// The Tab key goes round in what the message shows, until Escape.
#[derive(Clone)]
pub struct InsideKeys {
    pub trap: FocusHandle,
    pub area: StopArea,
    /// Has the keyboard after a click.
    pub page: FocusHandle,
    pub leave: Leave,
}

impl MessageKeys {
    pub fn is_inside(&self) -> bool {
        self.inside.is_some()
    }

    pub fn mark(self, message: Stateful<Div>) -> Stateful<Div> {
        let go_to = self.go_to;
        message
            .when(self.has_keys, |message| message.aria_active_descendant())
            .capture_any_mouse_down(move |_, _, cx| go_to(cx))
            .children(self.ring)
    }
}

/// The element stays when the user goes in and out, so that a GIF or a voice note plays on.
pub fn content_with_keys(inside: Option<InsideKeys>, content: impl IntoElement) -> AnyElement {
    const ID: &str = "message-content";
    let holder = div().w_full().child(content);
    let Some(inside) = inside else {
        return holder.id(ID).into_any_element();
    };
    let InsideKeys {
        trap,
        area,
        page,
        leave,
    } = inside;
    holder
        .relative()
        .child(area.ring())
        // The Enter that came in here opens no menu while it is held.
        .capture_action(|_: &Confirm, window, cx| {
            if window.key_is_held() {
                cx.stop_propagation();
            }
        })
        .on_any_mouse_down(move |_, window, cx| {
            if !window.default_prevented() {
                window.focus(&page, cx);
                window.prevent_default();
            }
        })
        .on_key_down(move |event, window, cx| {
            if event.keystroke.key == "escape" && !event.keystroke.modifiers.modified() {
                cx.stop_propagation();
                leave(window, cx);
            }
        })
        .focus_trap(ID, &trap)
        .into_any_element()
}
