//! What controls tell a screen reader, and how they answer its press.

use std::rc::Rc;

use app_base::ui_locale::tr;
use gpui_kit::base::actions::Cancel;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::key_stops::{key_stop, key_stops_wanted, passed_by_tab};

/// Only the Windows accessibility adapter passes on whether an element is expanded.
const EXPANDED_IS_REPORTED: bool = cfg!(target_os = "windows");

pub trait SpokenControl: StatefulInteractiveElement + Sized {
    /// `act` runs for a click and for a screen reader's press, wherever the element is. By default a
    /// press scrolls the element into view and clicks it there, with what else a click does.
    fn on_press(self, act: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static) -> Self {
        let act = Rc::new(act);
        let pressed = act.clone();
        let control = match key_stops_wanted() {
            true => key_stop(self),
            false => self,
        };
        control
            .on_click(move |event, window, cx| act(event, window, cx))
            .on_a11y_action(AccessibleAction::Click, move |_, window, cx| {
                pressed(&ClickEvent::default(), window, cx)
            })
    }

    /// Like `on_press`, for a control inside a row of a menu. A click goes on to the row, which
    /// closes the menu; a press ends here, so it closes the menu itself.
    fn on_press_in_menu(self, act: impl Fn(&mut Window, &mut App) + 'static) -> Self {
        let act = Rc::new(act);
        let pressed = act.clone();
        self.on_click(move |_, window, cx| act(window, cx))
            .on_a11y_action(AccessibleAction::Click, move |_, window, cx| {
                pressed(window, cx);
                window.dispatch_action(Box::new(Cancel), cx);
            })
    }

    /// Like `on_press`, for a control that opens and closes something. Windows asks such a control
    /// to expand or collapse and never to click. It takes both requests, open or not: several can
    /// arrive before the next frame.
    fn on_fold(
        self,
        open: bool,
        is_open: impl Fn(&App) -> bool + 'static,
        act: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        let (is_open, act) = (Rc::new(is_open), Rc::new(act));
        let pressed = act.clone();
        let mut control = self
            .aria_expanded(open)
            .on_press(move |event, window, cx| pressed(event, window, cx));
        for (request, opens) in [
            (AccessibleAction::Expand, true),
            (AccessibleAction::Collapse, false),
        ] {
            let (is_open, act) = (is_open.clone(), act.clone());
            control = control.on_a11y_action(request, move |_, window, cx| {
                if is_open(cx) != opens {
                    act(&ClickEvent::default(), window, cx)
                }
            });
        }
        control
    }

    /// For a control that is drawn but does nothing now.
    fn on_press_nothing(self) -> Self {
        let control = self
            .aria_disabled(true)
            .on_press(|_, _, cx| cx.stop_propagation());
        passed_by_tab(control, true)
    }

    fn button_named(self, label: impl Into<SharedString>) -> Self {
        self.role(Role::Button).aria_label(label)
    }

    /// For a button that shows only an icon: its name is also its tooltip.
    fn icon_button_named(self, label: impl Into<SharedString>) -> Self {
        let label = label.into();
        self.button_named(label.clone())
            .tooltip(move |window, cx| Tooltip::new(label.clone()).build(window, cx))
    }

    /// For a drawn text that is read as a piece of its own.
    fn text_reading(self, text: impl Into<SharedString>) -> Self {
        self.role(Role::Label).aria_value(text)
    }

    fn heading_reading(self, text: impl Into<SharedString>) -> Self {
        self.role(Role::Heading).aria_label(text)
    }

    fn group_named(self, label: impl Into<SharedString>) -> Self {
        self.role(Role::Group).aria_label(label)
    }
}

impl<E: StatefulInteractiveElement> SpokenControl for E {}

/// A drawn text that is read as a piece of its own. Without words there is nothing to read.
pub fn read_text(id: impl Into<ElementId>, text: impl Into<SharedString>) -> Stateful<Div> {
    let text = text.into();
    div()
        .id(id)
        .when(!text.is_empty(), |drawn| drawn.text_reading(text.clone()))
        .child(text)
}

/// Like `read_text`, and said when it appears or changes, as what is wrong in a form.
pub fn read_news(id: impl Into<ElementId>, text: impl Into<SharedString>) -> Stateful<Div> {
    read_text(id, text).aria_live_polite()
}

/// A drawn text that a screen reader lists as a heading, unless it is empty.
pub fn read_heading(id: impl Into<ElementId>, text: impl Into<SharedString>) -> Stateful<Div> {
    let text = text.into();
    div()
        .id(id)
        .when(!text.is_empty(), |drawn| {
            drawn.heading_reading(text.clone())
        })
        .child(text)
}

/// The parts that say something, with a short pause between them.
pub fn joined(parts: impl IntoIterator<Item = String>) -> String {
    let parts: Vec<String> = parts.into_iter().filter(|part| !part.is_empty()).collect();
    parts.join(", ")
}

/// Said when it appears and when the text changes. Nothing is drawn.
pub fn announcement(id: impl Into<ElementId>, text: String) -> impl IntoElement {
    div()
        .id(id)
        .absolute()
        .size(px(1.))
        .role(Role::Label)
        .aria_value(text)
        .aria_live_polite()
}

pub fn counted(name: &str, count: impl std::fmt::Display) -> String {
    format!("{name}: {count}")
}

/// Whether something is open, for the name of the control that opens it.
pub fn open_words(open: bool) -> String {
    words_for_open(open, EXPANDED_IS_REPORTED)
}

fn words_for_open(open: bool, reported: bool) -> String {
    match (reported, open) {
        (true, _) => String::new(),
        (false, true) => tr("sidebar.expanded"),
        (false, false) => tr("sidebar.collapsed"),
    }
}

#[cfg(test)]
mod tests {
    use app_base::ui_locale::locale_test_lock;

    use super::words_for_open;

    /// Saying it twice would be noise where the platform already reports the state.
    #[test]
    fn open_and_closed_are_words_only_where_the_platform_does_not_tell() {
        let _english = locale_test_lock();
        assert_eq!(words_for_open(true, false), "Expanded");
        assert_eq!(words_for_open(false, false), "Collapsed");
        assert_eq!(words_for_open(true, true), "");
        assert_eq!(words_for_open(false, true), "");
    }
}
