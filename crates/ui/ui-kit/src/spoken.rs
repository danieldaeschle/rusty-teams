//! What controls tell a screen reader, and how they answer its press.

use std::rc::Rc;

use gpui_kit::*;

pub trait SpokenControl: StatefulInteractiveElement + Sized {
    /// `act` runs for a click and for a screen reader's press. By default a press clicks the middle
    /// of the element, which hits something else when the element is scrolled out of view.
    fn on_press(self, act: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static) -> Self {
        let act = Rc::new(act);
        let pressed = act.clone();
        self.on_click(move |event, window, cx| act(event, window, cx))
            .on_a11y_action(AccessibleAction::Click, move |_, window, cx| {
                pressed(&ClickEvent::default(), window, cx)
            })
    }

    fn button_named(self, label: impl Into<SharedString>) -> Self {
        self.role(Role::Button).aria_label(label)
    }
}

impl<E: StatefulInteractiveElement> SpokenControl for E {}

/// The parts that say something, with a short pause between them.
pub fn joined(parts: impl IntoIterator<Item = String>) -> String {
    let parts: Vec<String> = parts.into_iter().filter(|part| !part.is_empty()).collect();
    parts.join(", ")
}

pub fn counted(name: &str, count: impl std::fmt::Display) -> String {
    format!("{name}: {count}")
}
