//! Enter goes into the message with the keyboard, to its links, files, pictures and reactions, and
//! Escape comes back to the message.

use std::rc::Rc;

use app_ui_kit::list_cursor::RING_WIDTH;
use gpui_kit::*;

use super::ConversationView;
use crate::views::message_keys::{InsideKeys, MessageParts};

pub(super) struct InsideMessage {
    message: Option<SharedString>,
    parts: MessageParts,
    /// The message is drawn with its stops before one of them gets the keyboard.
    is_entering: bool,
    /// The control of the message that has the keyboard, once it was scrolled into view.
    shown: Option<FocusHandle>,
    /// The messages can move below a dialog or picture, so the control is shown again after it.
    was_covered: bool,
}

impl InsideMessage {
    pub(super) fn new(cx: &App) -> Self {
        InsideMessage {
            message: None,
            parts: MessageParts::new(cx),
            is_entering: false,
            shown: None,
            was_covered: false,
        }
    }

    pub(super) fn enter(&mut self, message: SharedString) {
        self.message = Some(message);
        self.is_entering = true;
        self.shown = None;
        self.was_covered = false;
    }

    fn leave(&mut self) {
        self.message = None;
        self.is_entering = false;
        self.shown = None;
        self.was_covered = false;
    }

    pub(super) fn has_keyboard(&self, window: &Window, cx: &App) -> bool {
        self.message.is_some() && self.parts.has_keyboard(window, cx)
    }

    /// Whether a control of the message has the keyboard, and not a menu that it opened.
    pub(super) fn has_control(&self, window: &Window, cx: &App) -> bool {
        self.has_keyboard(window, cx) && window.focused(cx) == self.shown
    }

    /// Whether the control that had the keyboard is no longer drawn.
    fn lost_its_control(&self, window: &Window) -> bool {
        (self.shown.as_ref()).is_some_and(|control| !self.parts.contains(control, window))
    }

    pub(super) fn message(&self) -> Option<&SharedString> {
        self.message.as_ref()
    }
}

/// Where the keyboard is while a message is open for it.
enum Keyboard {
    Inside(FocusHandle),
    /// Nowhere, because the control that had it is gone.
    Lost,
    /// In a dialog, a picture or the menu of the message, which gives it back.
    InOverlay,
    /// The user took it somewhere else, for example with a click in the message box.
    Away,
}

impl ConversationView {
    /// Call it in each frame, once it is known whether the message has to be scrolled into view.
    pub(super) fn follow_inside(
        &mut self,
        has_to_scroll: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let inside = &mut self.message_cursor.inside;
        if !inside.is_entering && self.message_cursor.list.has_focus(window) {
            if let Some(message) = inside.message.clone() {
                // Not while the messages are drawn.
                cx.defer_in(window, move |this, _, cx| {
                    this.close_reaction_details_of(&message, cx)
                });
            }
            inside.leave();
        }
        if inside.message.is_none() {
            return;
        }
        cx.defer_in(window, move |this, window, cx| {
            if has_to_scroll {
                // The next frame has the message in view.
                cx.notify();
            } else if this.message_cursor.inside.is_entering {
                this.focus_first_control(window, cx);
            } else {
                this.follow_keyboard(window, cx);
            }
        });
    }

    /// The window moves the keyboard to its frame when a control with it goes, so this runs after.
    pub(super) fn follow_lost_keyboard(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.message_cursor.inside.message.is_some() {
            cx.defer_in(window, Self::follow_keyboard);
        }
    }

    fn focus_first_control(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let cursor = &mut self.message_cursor;
        // Another key can be faster than this frame.
        let is_there = cursor.list.has_focus(window)
            && cursor.list.chosen_row() == cursor.inside.message.as_ref();
        let inside = &mut cursor.inside;
        inside.is_entering = false;
        let has_control = is_there && inside.parts.focus_first(window, cx);
        if !has_control {
            inside.leave();
        }
        if is_there && !has_control {
            self.focus_messages(window, cx);
        }
        cx.notify();
    }

    fn follow_keyboard(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.message_cursor.inside.message.is_none() {
            return;
        }
        match self.keyboard(window, cx) {
            Keyboard::Inside(control) => self.show_control(control, window, cx),
            Keyboard::Lost => self.leave_message(window, cx),
            Keyboard::InOverlay => self.message_cursor.inside.was_covered = true,
            Keyboard::Away => {
                if let Some(message) = self.message_cursor.inside.message.clone() {
                    self.close_reaction_details_of(&message, cx);
                }
                self.message_cursor.inside.leave();
                cx.notify();
            }
        }
    }

    fn keyboard(&self, window: &Window, cx: &App) -> Keyboard {
        let (inside, page) = (&self.message_cursor.inside, &self.focus_handle);
        let is_lost = inside.lost_its_control(window);
        match window.focused(cx) {
            // A menu that a file or a link opened lies in the message too, and is no Tab stop.
            Some(focused) if inside.parts.contains(&focused, window) => {
                match focused.tab_stop || inside.shown.as_ref() == Some(&focused) {
                    true => Keyboard::Inside(focused),
                    false => Keyboard::InOverlay,
                }
            }
            Some(_) if self.is_in_menu_of(inside.message(), window, cx) => Keyboard::InOverlay,
            Some(focused) if page.contains(&focused, window) => Keyboard::Away,
            // The main window gives it to its frame, which holds the page.
            Some(focused) if focused.contains(page, window) => match is_lost {
                true => Keyboard::Lost,
                false => Keyboard::Away,
            },
            Some(focused) if inside.shown.as_ref() != Some(&focused) => Keyboard::InOverlay,
            _ => Keyboard::Lost,
        }
    }

    /// Scrolls to the control that the Tab key went to.
    fn show_control(&mut self, control: FocusHandle, window: &Window, cx: &mut Context<Self>) {
        let inside = &mut self.message_cursor.inside;
        let is_new = inside.shown.as_ref() != Some(&control);
        if !is_new && !inside.was_covered {
            return;
        }
        if let Some(place) = inside.parts.stop_with_keyboard(window, cx) {
            inside.shown = Some(control);
            inside.was_covered = false;
            self.scroll_to_show(place.dilate(px(RING_WIDTH)), cx);
            if is_new {
                // The list of who reacted can lie over this control.
                self.close_reaction_details(cx);
            }
        }
    }

    pub(super) fn leave_message(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.message_cursor.inside.leave();
        self.focus_messages(window, cx);
        cx.notify();
    }

    pub(super) fn inside_keys(&self, cx: &Context<Self>) -> InsideKeys {
        let view = cx.weak_entity();
        InsideKeys {
            parts: self.message_cursor.inside.parts.clone(),
            page: self.focus_handle.clone(),
            leave: Rc::new(move |window, cx| {
                view.update(cx, |this, cx| {
                    // The list of who reacted closes first.
                    match this.reaction_details.is_some() {
                        true => this.close_reaction_details(cx),
                        false => this.leave_message(window, cx),
                    }
                })
                .ok();
            }),
            open_menu: None,
        }
    }
}
