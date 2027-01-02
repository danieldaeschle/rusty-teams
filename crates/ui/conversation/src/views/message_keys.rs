//! What a message has to know about the keyboard: whether it has it, and how to take it.

use std::rc::Rc;

use app_ui_kit::key_stops::{StopArea, with_key_stops};
use app_ui_kit::list_cursor::opens_a_menu;
use gpui_kit::base::actions::Confirm;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::message_row::OpenMessageContext;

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

/// The Tab key goes round in what belongs to the message, until Escape.
#[derive(Clone)]
pub struct InsideKeys {
    pub parts: MessageParts,
    /// Has the keyboard after a click.
    pub page: FocusHandle,
    pub leave: Leave,
    /// The menu of the message, for a control without a menu of its own.
    pub open_menu: Option<OpenMessageContext>,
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

actions!(inside_message, [NextStop, PreviousStop]);

const KEY_CONTEXT: &str = "InsideMessage";

pub fn bind_keys(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("tab", NextStop, Some(KEY_CONTEXT)),
        KeyBinding::new("shift-tab", PreviousStop, Some(KEY_CONTEXT)),
    ]);
}

/// The replies of a post lie between its parts. They are messages of their own.
#[derive(Clone, Copy)]
pub enum Part {
    Content,
    /// "Show 9 more replies".
    HiddenReplies,
    /// The line with the number of replies, or the button for a reply.
    Thread,
}

impl Part {
    fn id(self) -> &'static str {
        match self {
            Part::Content => "message-content",
            Part::HiddenReplies => "message-hidden-replies",
            Part::Thread => "message-thread",
        }
    }
}

/// The parts of the message that has the keyboard, in the order of `Part`.
#[derive(Clone)]
pub struct MessageParts([(FocusHandle, StopArea); 3]);

impl MessageParts {
    pub fn new(cx: &App) -> Self {
        MessageParts(std::array::from_fn(|_| {
            (cx.focus_handle(), StopArea::default())
        }))
    }

    pub fn contains(&self, control: &FocusHandle, window: &Window) -> bool {
        (self.0.iter()).any(|(part, _)| part.contains(control, window))
    }

    pub fn has_keyboard(&self, window: &Window, cx: &App) -> bool {
        self.part_with_keyboard(window, cx).is_some()
    }

    fn part_with_keyboard(&self, window: &Window, cx: &App) -> Option<usize> {
        (self.0.iter()).position(|(part, _)| part.contains_focused(window, cx))
    }

    /// Where the control with the keyboard is, if it is one of the message.
    pub fn stop_with_keyboard(&self, window: &Window, cx: &App) -> Option<Bounds<Pixels>> {
        let (_, area) = &self.0[self.part_with_keyboard(window, cx)?];
        area.stop_with_keyboard(window)
    }

    /// Gives the first control the keyboard, and says whether there is one.
    pub fn focus_first(&self, window: &mut Window, cx: &mut App) -> bool {
        (self.0.iter()).any(|(part, _)| focus_first_in(part, window, cx).is_some())
    }

    /// Goes round in the parts. What lies between them, such as a field in a reply, is no stop.
    fn go_on(&self, towards: Towards, window: &mut Window, cx: &mut App) {
        let (Some(before), Some(here)) = (window.focused(cx), self.part_with_keyboard(window, cx))
        else {
            return;
        };
        towards.step(window, cx);
        if self.has_keyboard(window, cx) {
            return;
        }
        let count = self.0.len();
        let has_control = (1..=count).any(|distance| {
            let part = match towards {
                Towards::Next => here + distance,
                Towards::Previous => here + count - distance,
            };
            towards.enter(&self.0[part % count].0, window, cx)
        });
        if !has_control {
            window.focus(&before, cx);
        }
    }
}

/// Gives the first control in `part` the keyboard, if there is one.
fn focus_first_in(part: &FocusHandle, window: &mut Window, cx: &mut App) -> Option<FocusHandle> {
    window.focus(part, cx);
    window.focus_next(cx);
    (window.focused(cx)).filter(|control| control != part && part.contains(control, window))
}

/// Gives the last control in `part` the keyboard, and says whether there is one.
fn focus_last_in(part: &FocusHandle, window: &mut Window, cx: &mut App) -> bool {
    let Some(first) = focus_first_in(part, window, cx) else {
        return false;
    };
    let mut last = first.clone();
    loop {
        window.focus_next(cx);
        match window.focused(cx) {
            Some(next) if next != first && part.contains(&next, window) => last = next,
            _ => break,
        }
    }
    window.focus(&last, cx);
    true
}

#[derive(Clone, Copy)]
pub(super) enum Towards {
    Next,
    Previous,
}

impl Towards {
    pub(super) fn step(self, window: &mut Window, cx: &mut App) {
        match self {
            Towards::Next => window.focus_next(cx),
            Towards::Previous => window.focus_prev(cx),
        }
    }

    /// The control of `part` that comes first in this direction. Says whether there is one.
    pub(super) fn enter(self, part: &FocusHandle, window: &mut Window, cx: &mut App) -> bool {
        match self {
            Towards::Next => focus_first_in(part, window, cx).is_some(),
            Towards::Previous => focus_last_in(part, window, cx),
        }
    }
}

/// `go_on` runs instead of what the Tab key does in the rest of the window.
pub(super) fn on_tab<E: InteractiveElement>(
    element: E,
    go_on: impl Fn(Towards, &mut Window, &mut App) + 'static,
) -> E {
    let go_on = Rc::new(go_on);
    let go_back = go_on.clone();
    element
        .key_context(KEY_CONTEXT)
        .on_action(move |_: &NextStop, window, cx| go_on(Towards::Next, window, cx))
        .on_action(move |_: &PreviousStop, window, cx| go_back(Towards::Previous, window, cx))
}

/// What is drawn below a message or its replies, where the Tab key goes from the message.
pub fn below_with_keys<E: IntoElement>(
    inside: Option<InsideKeys>,
    part: Part,
    draw: impl FnOnce() -> E,
) -> AnyElement {
    let drawn = with_key_stops(inside.is_some(), draw);
    part_with_keys(inside, part, drawn)
}

pub fn content_with_keys(inside: Option<InsideKeys>, content: impl IntoElement) -> AnyElement {
    part_with_keys(inside, Part::Content, content)
}

/// The element stays when the user goes in and out, so that a GIF or a voice note plays on.
fn part_with_keys(inside: Option<InsideKeys>, part: Part, content: impl IntoElement) -> AnyElement {
    let holder = div().id(part.id()).w_full().child(content);
    let Some(inside) = inside else {
        return holder.into_any_element();
    };
    let InsideKeys {
        parts,
        page,
        leave,
        open_menu,
    } = inside;
    let (focus, area) = parts.0[part as usize].clone();
    let holder = on_tab(holder, move |towards, window, cx| {
        parts.go_on(towards, window, cx)
    });
    holder
        .relative()
        .track_focus(&focus)
        .child(area.clone().ring())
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
            if opens_a_menu(&event.keystroke)
                && !window.key_is_held()
                && let (Some(open_menu), Some(control)) = (&open_menu, area.drawn_stop())
            {
                cx.stop_propagation();
                open_menu(control.center(), window, cx);
            }
        })
        .into_any_element()
}
