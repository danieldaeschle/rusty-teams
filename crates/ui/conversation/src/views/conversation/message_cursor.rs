//! The keyboard in the messages of a chat or a channel: one stop of the Tab key, and the arrow
//! keys go from message to message.

use std::rc::Rc;

use app_ui_kit::list_cursor::{ListCursor, ListKey, ListMarks, RING_WIDTH};
use gpui_kit::component::ElementExt as _;
use gpui_kit::*;

use super::ConversationView;
use super::inside_message::InsideMessage;
use super::paging::MessageScroll;
use crate::forward_selection::block_reason;
use crate::rows::{MessageRow, Row};
use crate::views::message_keys::{InsideKeys, MESSAGE_RING_TAG, MessageKeys};
use crate::views::message_row::OpenMessageContext;

/// Room at the lower end of the list, with the padding of a message.
const EDGE: f32 = 32.;

/// Each message with the row it is drawn in: a post shares its row with its replies.
type Messages = Vec<(SharedString, usize)>;

pub(super) struct MessageCursor {
    pub(super) list: ListCursor,
    had_focus: bool,
    /// The keyboard is in the menu of the chosen message, which is on the screen.
    is_in_menu: bool,
    /// What a page key wants.
    choose_next: Option<End>,
    pub(super) inside: InsideMessage,
}

impl MessageCursor {
    pub(super) fn new(cx: &App) -> Self {
        MessageCursor {
            list: ListCursor::new(MESSAGE_RING_TAG, cx),
            had_focus: false,
            is_in_menu: false,
            choose_next: None,
            inside: InsideMessage::new(cx),
        }
    }
}

/// An end of the part of the messages that is on the screen.
#[derive(Clone, Copy)]
enum End {
    Top,
    Bottom,
}

/// The cursor in one frame.
#[derive(Clone)]
pub(super) struct MessageMarks {
    view: WeakEntity<ConversationView>,
    marks: ListMarks,
    has_to_scroll: bool,
    shows_ring: bool,
    inside: Option<(SharedString, InsideKeys)>,
}

impl MessageMarks {
    /// `open_menu` is none for a message without a menu.
    pub(super) fn of(
        &self,
        message: &MessageRow,
        open_menu: Option<OpenMessageContext>,
    ) -> MessageKeys {
        let (view, key) = (self.view.clone(), SharedString::from(message.key.clone()));
        MessageKeys {
            has_keys: self.marks.is_on(&message.key),
            inside: self.inside_keys(&message.key, open_menu.clone()),
            ring: self.ring(&message.key, open_menu),
            go_to: Rc::new(move |cx| {
                view.update(cx, |this, _| this.message_cursor.list.go_to(key.clone()))
                    .ok();
            }),
        }
    }

    fn inside_keys(&self, key: &str, open_menu: Option<OpenMessageContext>) -> Option<InsideKeys> {
        let (message, keys) = self.inside.as_ref()?;
        let view = self.view.clone();
        // The key also comes here from a menu that a link or a file opened.
        let open_menu = open_menu.map(|open_menu| -> OpenMessageContext {
            Rc::new(move |place, window, cx| {
                let has_control = view.read_with(cx, |this, cx| {
                    this.message_cursor.inside.has_control(window, cx)
                });
                if has_control.is_ok_and(|has_control| has_control) {
                    open_menu(place, window, cx);
                }
            })
        });
        (message == key).then(|| InsideKeys {
            open_menu,
            ..keys.clone()
        })
    }

    fn ring(&self, key: &str, open_menu: Option<OpenMessageContext>) -> Option<AnyElement> {
        let ring = self.marks.ring(key)?;
        let ring = match self.shows_ring {
            true => ring,
            false => ring.invisible(),
        };
        let (view, has_to_scroll) = (self.view.clone(), self.has_to_scroll);
        let menu_wanted = self.marks.menu_wanted();
        if !has_to_scroll && !menu_wanted.get() {
            return Some(ring.into_any_element());
        }
        let ring = ring.on_prepaint(move |ring, window, cx| {
            // The bounds lie inside the border of the ring.
            let message = ring.dilate(px(RING_WIDTH));
            window.defer(cx, move |window, cx| {
                let scrolls = |this: &mut ConversationView, cx: &mut Context<_>| {
                    has_to_scroll && this.scroll_to_show(message, cx)
                };
                // After a move the next frame opens the menu, where the message stays.
                let Ok(false) = view.update(cx, scrolls) else {
                    return;
                };
                if let Ok(Some(place)) = view.read_with(cx, |this, _| this.middle_of(message))
                    && menu_wanted.take()
                    && let Some(open_menu) = open_menu
                {
                    open_menu(place, window, cx);
                }
            });
        });
        Some(ring.into_any_element())
    }
}

impl ConversationView {
    fn messages(&self) -> Messages {
        let rows = self.rows.borrow();
        let mut messages = Messages::new();
        for (index, row) in rows.iter().enumerate() {
            messages.extend(
                row.messages()
                    .map(|message| (message.key.clone().into(), index)),
            );
        }
        messages
    }

    /// Whether there are messages on the page that the keys can go to.
    fn has_messages(&self, cx: &App) -> bool {
        let has_request_page =
            (self.chat_request(cx)).is_some_and(|request| self.shows_request_page(&request));
        self.shows_messages()
            && !has_request_page
            && (self.rows.borrow().iter()).any(|row| row.messages().next().is_some())
    }

    /// Where the Tab key stops for the messages.
    pub(super) fn message_focus(&self, cx: &App) -> FocusHandle {
        self.message_cursor.list.tab_stop(self.has_messages(cx))
    }

    /// For a key that goes to the messages.
    pub fn focus_messages(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.has_messages(cx) {
            window.focus(&self.message_focus(cx), cx);
        } else {
            self.focus_page(window, cx);
        }
    }

    /// Call it once in each frame, before the messages are drawn.
    pub(super) fn message_marks(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> MessageMarks {
        let has_focus = self.message_cursor.list.has_focus(window);
        let messages = match has_focus {
            true => self.messages(),
            false => Messages::new(),
        };
        let has_to_scroll = has_focus && {
            self.follow_focus(&messages, cx);
            self.choose_after_this_frame(window, cx);
            self.scroll_to_chosen_row(&messages, window, cx)
        };
        self.follow_inside(has_to_scroll, window, cx);
        let marks = self.message_cursor.list.marks(&messages, window);
        if !has_focus {
            self.message_cursor.had_focus = false;
            self.message_cursor.is_in_menu = self.is_in_menu_of_chosen_message(window, cx);
            marks.menu_wanted().set(false);
        }
        MessageMarks {
            view: cx.weak_entity(),
            marks,
            has_to_scroll,
            shows_ring: window.last_input_was_keyboard(),
            inside: (self.message_cursor.inside.message())
                .map(|message| (message.clone(), self.inside_keys(cx))),
        }
    }

    /// The keyboard starts at the message it was on, or at the newest one on the screen.
    fn follow_focus(&mut self, messages: &Messages, cx: &App) {
        if std::mem::replace(&mut self.message_cursor.had_focus, true) {
            return;
        }
        // A reaction picked in the menu changes the height of the message: where it lies is known
        // only after this frame.
        let comes_from_menu = std::mem::take(&mut self.message_cursor.is_in_menu);
        if !comes_from_menu && !self.shows_chosen_message(messages, cx) {
            let newest = match self.feed_newest_first(cx) {
                true => End::Top,
                false => End::Bottom,
            };
            self.choose_in_view(messages, newest, cx);
        }
        self.message_cursor.list.stay_in_place();
    }

    pub(super) fn is_in_menu_of(
        &self,
        message: Option<&SharedString>,
        window: &Window,
        cx: &App,
    ) -> bool {
        message
            .and_then(|message| self.context_menu_for(message))
            .is_some_and(|menu| menu.has_keyboard(window, cx))
    }

    fn is_in_menu_of_chosen_message(&self, window: &Window, cx: &App) -> bool {
        self.is_in_menu_of(self.message_cursor.list.chosen_row(), window, cx)
            && self.shows_chosen_message(&self.messages(), cx)
    }

    /// After a page key it is known only once the messages are drawn which ones are in view.
    fn choose_after_this_frame(&mut self, window: &Window, cx: &mut Context<Self>) {
        let Some(end) = self.message_cursor.choose_next.take() else {
            return;
        };
        let view = cx.weak_entity();
        window.on_next_frame(move |_, cx| {
            view.update(cx, |this, cx| {
                this.choose_in_view(&this.messages(), end, cx);
                cx.notify();
            })
            .ok();
        });
    }

    /// Brings the row of the message on the screen, if the message has to be shown. The message
    /// itself is found once it is drawn.
    fn scroll_to_chosen_row(
        &mut self,
        messages: &Messages,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let to_show = self.message_cursor.list.follow_row(messages, window);
        let (Some(&row), Some(view)) = (to_show, self.view_of_messages()) else {
            return false;
        };
        self.scroller.update(cx, |scroller, cx| {
            let bounds = scroller.item_bounds(row);
            let is_above = match bounds {
                Some(bounds) => bounds.top() < view.top(),
                None => row < scroller.top_item(),
            };
            match bounds {
                Some(bounds) if shows_enough(bounds, view) => {}
                _ if is_above => scroller.scroll_up_to_item(row, view.size.height, cx),
                Some(bounds) => {
                    let to_its_start = bounds.top() - view.top();
                    let to_its_end = bounds.bottom() - view.bottom();
                    scroller.scroll_by(to_its_start.min(to_its_end), cx);
                }
                None => {
                    scroller.scroll_to_item(row, cx);
                }
            }
        });
        true
    }

    /// The part of the window where messages can be read, without what lies over its lower end.
    fn view_of_messages(&self) -> Option<Bounds<Pixels>> {
        let mut view = self.timeline_bounds.get()?;
        let covered = self.transcript_look.map_or(0., |look| look.room_below);
        view.size.height -= px(covered);
        Some(view)
    }

    /// Whether the whole message is on the screen, none when no part of it is.
    fn part_in_view(&self, message: &str, row: usize, cx: &App) -> Option<bool> {
        let view = self.view_of_messages()?;
        let message = self.bounds_in_row(message, row, cx)?;
        let is_whole = message.top() >= view.top() && message.bottom() <= view.bottom();
        let shows = message.top() < view.bottom() && message.bottom() > view.top();
        shows.then_some(is_whole)
    }

    fn shows_chosen_message(&self, messages: &Messages, cx: &App) -> bool {
        let chosen = self.message_cursor.list.chosen_row();
        (messages.iter())
            .find(|(key, _)| Some(key) == chosen)
            .is_some_and(|(key, row)| self.part_in_view(key, *row, cx).is_some())
    }

    /// The first or the last message that is on the screen, a whole one if there is one.
    /// Says whether there is one.
    fn choose_in_view(&mut self, messages: &Messages, end: End, cx: &App) -> bool {
        let in_view = messages.iter().filter_map(|(key, row)| {
            let is_whole = self.part_in_view(key, *row, cx)?;
            Some((key, is_whole))
        });
        let in_view: Vec<_> = match end {
            End::Top => in_view.collect(),
            End::Bottom => in_view.rev().collect(),
        };
        let whole = in_view.iter().find(|(_, is_whole)| *is_whole);
        let Some((key, _)) = whole.or(in_view.first()) else {
            return false;
        };
        let key = (*key).clone();
        self.message_cursor.list.go_to(key);
        true
    }

    /// Moves the messages as little as it takes to show this message or control, its start when it
    /// is too tall. Says whether they moved.
    pub(super) fn scroll_to_show(&mut self, place: Bounds<Pixels>, cx: &mut Context<Self>) -> bool {
        let Some(view) = self.view_of_messages() else {
            return false;
        };
        let above = place.top() - view.top();
        let below = place.bottom() - view.bottom();
        let distance = match above < px(0.) {
            true => above,
            false => below.clamp(px(0.), above),
        };
        let moves = distance.abs() >= px(1.);
        if moves {
            self.scroller
                .update(cx, |scroller, cx| scroller.scroll_by(distance, cx));
            cx.notify();
        }
        moves
    }

    /// The middle of the part that is on the screen, for the menu of the message.
    fn middle_of(&self, message: Bounds<Pixels>) -> Option<Point<Pixels>> {
        let part = message.intersect(&self.view_of_messages()?);
        (part.size.height > px(0.)).then(|| part.center())
    }

    pub(super) fn on_message_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.message_cursor.list.has_focus(window) {
            self.go_to_messages_from_page(event, window, cx);
            return;
        }
        let messages = self.messages();
        if self.comes_back_to_view(event, &messages, cx) {
            cx.stop_propagation();
            cx.notify();
            return;
        }
        let shown = (self.message_cursor.list.chosen_row().cloned())
            .filter(|_| self.shows_chosen_message(&messages, cx));
        self.load_more_past(event, &messages, cx);
        let Some(key) = self.message_cursor.list.key(event, &messages, window) else {
            return;
        };
        cx.stop_propagation();
        cx.notify();
        if let ListKey::Press(message) = key {
            self.press_message(&message, cx);
        }
        // A message can be taller than the view, and the user has read to somewhere in it. Up at
        // the first message shows what lies above it, and then the start of the message.
        let list = &mut self.message_cursor.list;
        let is_same = shown.is_some() && shown.as_ref() == list.chosen_row();
        if is_same && !matches!(arrow_key(event), Some(End::Top)) {
            list.stay_in_place();
        }
    }

    /// An arrow key after a click on the messages, or after a channel was opened.
    fn go_to_messages_from_page(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let on_page = self.focus_handle.is_focused(window) && self.has_messages(cx);
        if on_page && arrow_key(event).is_some() {
            cx.stop_propagation();
            self.focus_messages(window, cx);
        }
    }

    /// After the messages were scrolled away, an arrow key goes on with what is on the screen.
    fn comes_back_to_view(&mut self, event: &KeyDownEvent, messages: &Messages, cx: &App) -> bool {
        let Some(end) = arrow_key(event) else {
            return false;
        };
        let first_met = match end {
            End::Top => End::Bottom,
            End::Bottom => End::Top,
        };
        !self.shows_chosen_message(messages, cx) && self.choose_in_view(messages, first_met, cx)
    }

    /// Shows the "Loading" line that lies past the first or the last message. It loads more.
    fn load_more_past(
        &mut self,
        event: &KeyDownEvent,
        messages: &Messages,
        cx: &mut Context<Self>,
    ) {
        let (at_end, line) = match arrow_key(event) {
            Some(End::Top) => (messages.first(), 0),
            Some(End::Bottom) => (messages.last(), self.rows.borrow().len().saturating_sub(1)),
            None => return,
        };
        let chosen = self.message_cursor.list.chosen_row();
        if at_end.is_some_and(|(key, _)| Some(key) == chosen) {
            self.resume_older(cx);
            self.scroller.update(cx, |scroller, cx| match line {
                0 => scroller.scroll_to_item(0, cx),
                last => scroller.reveal_item_bottom(last, cx),
            });
        }
    }

    /// Goes into the message, or picks it while the user picks some to forward.
    fn press_message(&mut self, key: &str, cx: &mut Context<Self>) {
        let Some(snapshot) = self.active_forward_selection(cx) else {
            self.message_cursor.inside.enter(key.to_owned().into());
            return;
        };
        let can_be_picked = (self.rows.borrow().iter())
            .flat_map(Row::messages)
            .filter(|message| message.key == key)
            .any(|message| {
                block_reason(message, &snapshot.selection, snapshot.image_count).is_none()
            });
        if can_be_picked {
            self.app
                .update(cx, |state, cx| state.toggle_forward_selected(key, cx));
        }
    }

    /// Home, End and the page keys scroll the messages and take the cursor along.
    pub(super) fn move_message_cursor(
        &mut self,
        scroll: MessageScroll,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.message_cursor.inside.has_control(window, cx) {
            self.leave_message(window, cx);
        }
        if !self.shows_messages() || !self.message_cursor.list.has_focus(window) {
            return false;
        }
        self.scroll_messages(scroll, cx);
        let messages = self.messages();
        let list = &mut self.message_cursor.list;
        match scroll {
            MessageScroll::Top => list.move_by(&messages, isize::MIN),
            MessageScroll::Bottom => {
                list.move_by(&messages, isize::MAX);
                list.stay_in_place();
            }
            MessageScroll::PageUp => self.message_cursor.choose_next = Some(End::Top),
            MessageScroll::PageDown => self.message_cursor.choose_next = Some(End::Bottom),
        }
        cx.notify();
        true
    }
}

/// Whether the row is drawn for sure: the list leaves out one that only touches its edge.
fn shows_enough(row: Bounds<Pixels>, view: Bounds<Pixels>) -> bool {
    let shown = row.bottom().min(view.bottom()) - row.top().max(view.top());
    shown >= row.size.height.min(px(EDGE))
}

/// Which way an arrow key goes.
fn arrow_key(event: &KeyDownEvent) -> Option<End> {
    match event.keystroke.key.as_str() {
        _ if event.keystroke.modifiers.modified() => None,
        "up" => Some(End::Top),
        "down" => Some(End::Bottom),
        _ => None,
    }
}
