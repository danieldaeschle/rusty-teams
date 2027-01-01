//! What a message has to know about the keyboard: whether it has it, and how to take it.

use std::rc::Rc;

use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

pub const MESSAGE_RING_TAG: &str = "conversation/message-with-keys";

pub struct MessageKeys {
    pub has_keys: bool,
    pub ring: Option<AnyElement>,
    /// The keys go on from a message that was pressed with the mouse.
    pub go_to: Rc<dyn Fn(&mut App)>,
}

impl MessageKeys {
    pub fn mark(self, message: Stateful<Div>) -> Stateful<Div> {
        let go_to = self.go_to;
        message
            .when(self.has_keys, |message| message.aria_active_descendant())
            .capture_any_mouse_down(move |_, _, cx| go_to(cx))
            .children(self.ring)
    }
}
