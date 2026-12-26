//! "Add a room or location" of a new meeting: rooms of the organization with their
//! availability and size, or any typed place.

use std::collections::HashSet;
use std::time::Duration;

use chrono::{DateTime, Utc};
use gpui_kit::assets::IconName;
use gpui_kit::component::input::{
    Backspace, Enter, Escape, Input, InputEvent, InputState, MoveDown, MoveUp,
};
use gpui_kit::component::{ElementExt as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use graph::MeetingRoom;
use tokio::sync::oneshot::Receiver;

use super::new_chat::{CHIP_REMOVE_SIZE, INPUT_MIN_WIDTH, floating_list};
use super::switcher::clamp_highlight;
use super::widgets::icon;
use crate::app_state::AppState;
use crate::call::{RoomList, RoomStatus, RoomStatuses, suggested_rooms};
use crate::i18n::tr;
use crate::theme::{self, ElevatedSurface as _};

/// Teams suggests three rooms before anything is typed.
const SUGGESTED_LIMIT: usize = 3;
const RESULT_LIMIT: usize = 5;
/// Rooms asked for availability at once: seven requests of twenty.
const STATUS_LIMIT: usize = 140;
/// More rows than the list shows at once, so a room is asked for before it scrolls into view.
const ROWS_IN_VIEW: usize = 20;
const CHECK_DEBOUNCE: Duration = Duration::from_millis(250);
const ROW_HEIGHT: f32 = 40.;
const LIST_MAX_HEIGHT: f32 = 220.;
const ICON_SIZE: f32 = 28.;
const DETAIL_SIZE: f32 = 11.5;
const CHIP_NAME_MAX_WIDTH: f32 = 180.;

pub const ROOM_FIELD_TAG: &str = "new-meeting/room";
pub const ROOM_POPUP_TAG: &str = "new-meeting/room/popup";
pub const BROWSE_ROOMS_TAG: &str = "new-meeting/room/browse";

/// Debug selector of a room in the list.
pub fn room_row_selector(index: usize) -> String {
    format!("{ROOM_FIELD_TAG}/row/{index}")
}

/// What the arrow keys are on.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Highlight {
    /// Address of a room. Not its row: the rows move when the availability arrives.
    Room(String),
    /// "Browse all rooms".
    Browse,
}

type MeetingWindow = (DateTime<Utc>, DateTime<Utc>);

pub struct RoomField {
    app: Entity<AppState>,
    query: Entity<InputState>,
    rooms: RoomList,
    statuses: RoomStatuses,
    window: Option<MeetingWindow>,
    /// People who need a seat, the organizer included.
    people: usize,
    picked: Vec<MeetingRoom>,
    open: bool,
    /// "Browse all rooms" was picked.
    browsing: bool,
    /// The text was there before browsing, so it does not filter until it is changed.
    ignore_text: bool,
    /// The meeting is a series.
    repeats: bool,
    highlighted: Option<Highlight>,
    /// Where the field was drawn, for the floating list.
    bounds: Bounds<Pixels>,
    /// Rooms asked for the current time, with or without an answer.
    asked: HashSet<String>,
    list_scroll: ScrollHandle,
    load: Option<Task<()>>,
    /// Runs until every room in view was asked for.
    check: Option<Task<()>>,
    _subscription: Subscription,
}

fn matching_rooms(rooms: &[MeetingRoom], query: &str) -> Vec<MeetingRoom> {
    let query = query.trim().to_lowercase();
    let matches = |text: &str| text.to_lowercase().contains(&query);
    rooms
        .iter()
        .filter(|room| {
            matches(&room.name)
                || matches(&room.address)
                || room.building.as_deref().is_some_and(matches)
        })
        .cloned()
        .collect()
}

impl RoomField {
    pub fn new(app: Entity<AppState>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let query = cx.new(|cx| {
            InputState::new(window, cx).placeholder(tr("calls.meeting.location_placeholder"))
        });
        let subscription = cx.subscribe_in(&query, window, Self::on_query_event);
        let mut field = RoomField {
            app,
            query,
            rooms: RoomList::Loading,
            statuses: RoomStatuses::new(),
            window: None,
            people: 1,
            picked: Vec::new(),
            open: false,
            browsing: false,
            ignore_text: false,
            repeats: false,
            highlighted: None,
            bounds: Bounds::default(),
            asked: HashSet::new(),
            list_scroll: ScrollHandle::new(),
            load: None,
            check: None,
            _subscription: subscription,
        };
        field.load_rooms(cx);
        field
    }

    pub fn picked(&self) -> &[MeetingRoom] {
        &self.picked
    }

    /// Text left in the field: a place that is not a room.
    pub fn typed_location(&self, cx: &App) -> Option<String> {
        let text = self.query_text(cx);
        (!text.is_empty()).then_some(text)
    }

    /// Fills in a place that is not a picked room.
    pub fn set_location(&mut self, place: String, window: &mut Window, cx: &mut Context<Self>) {
        self.query
            .update(cx, |query, cx| query.set_value(place, window, cx));
        self.open = false;
    }

    pub fn set_people(&mut self, people: usize, cx: &mut Context<Self>) {
        if self.people != people {
            self.people = people;
            cx.notify();
        }
    }

    pub fn set_repeats(&mut self, repeats: bool, cx: &mut Context<Self>) {
        self.repeats = repeats;
        cx.notify();
    }

    #[cfg(test)]
    pub fn checked_window(&self) -> Option<MeetingWindow> {
        self.window
    }

    /// The time the rooms are checked for; `None` while the form has no valid one.
    pub fn set_window(&mut self, window: Option<MeetingWindow>, cx: &mut Context<Self>) {
        if self.window != window {
            self.window = window;
            self.check_rooms(cx);
        }
    }

    fn query_text(&self, cx: &App) -> String {
        self.query.read(cx).value().trim().to_owned()
    }

    fn load_rooms(&mut self, cx: &mut Context<Self>) {
        self.rooms = RoomList::Loading;
        let answer = self.app.read(cx).meeting_rooms();
        self.load = Some(cx.spawn(async move |this, cx| {
            let rooms = answer.await;
            this.update(cx, |field, cx| {
                field.rooms = match rooms {
                    Ok(Ok(rooms)) => RoomList::Loaded(rooms),
                    _ => RoomList::Failed,
                };
                field.check_rooms(cx);
            })
            .ok();
        }));
    }

    /// Forgets every answer and asks again. An answer for another time is dropped at once, so a
    /// room never shows as free for a time it was not checked for.
    fn check_rooms(&mut self, cx: &mut Context<Self>) {
        self.statuses.clear();
        self.asked.clear();
        self.check = None;
        cx.notify();
        self.check_shown(cx);
    }

    /// Asks for the rooms now shown that were not asked for yet. Batches run one after another
    /// and each looks at the list anew, so it follows the text and the scroll position.
    fn check_shown(&mut self, cx: &mut Context<Self>) {
        if self.check.is_some() || self.next_batch(cx).is_empty() {
            return;
        }
        self.check = Some(cx.spawn(async move |this, cx| {
            loop {
                // The time and the text change with every typed character.
                cx.background_executor().timer(CHECK_DEBOUNCE).await;
                let Ok(Some(answer)) = this.update(cx, |field, cx| field.request_batch(cx)) else {
                    break;
                };
                let statuses = answer.await.unwrap_or_default();
                this.update(cx, |field, cx| {
                    field.statuses.extend(statuses);
                    cx.notify();
                })
                .ok();
            }
            this.update(cx, |field, _| field.check = None).ok();
        }));
    }

    fn request_batch(&mut self, cx: &mut Context<Self>) -> Option<Receiver<RoomStatuses>> {
        let (start, end) = self.window?;
        let addresses = self.next_batch(cx);
        if addresses.is_empty() {
            return None;
        }
        self.asked.extend(addresses.iter().cloned());
        Some(self.app.read(cx).room_statuses(addresses, start, end))
    }

    /// Nothing while every room in view was asked for. Otherwise a full batch, from the rooms in
    /// view on.
    fn next_batch(&self, cx: &App) -> Vec<String> {
        if self.window.is_none() {
            return Vec::new();
        }
        let RoomList::Loaded(rooms) = &self.rooms else {
            return Vec::new();
        };
        let scrolled = -f32::from(self.list_scroll.offset().y) / ROW_HEIGHT;
        let results = self.results(cx);
        let listed = &results[(scrolled.max(0.) as usize).min(results.len())..];
        // The list scrolls to the highlighted room only when it is drawn next.
        let highlighted = results.iter().position(|room| self.is_highlighted(room));
        let near_highlight = highlighted.map_or(&results[..0], |row| {
            &results[row.saturating_sub(ROWS_IN_VIEW / 2)..]
        });
        let unasked = |room: &&MeetingRoom| !self.asked.contains(&room.address);
        let in_view = self
            .picked
            .iter()
            .chain(near_highlight.iter().take(ROWS_IN_VIEW))
            .chain(listed.iter().take(ROWS_IN_VIEW));
        if !in_view.clone().any(|room| unasked(&room)) {
            return Vec::new();
        }
        let mut seen = HashSet::new();
        in_view
            .chain(listed)
            .chain(rooms)
            .filter(unasked)
            .filter(|room| seen.insert(room.address.as_str()))
            .take(STATUS_LIMIT)
            .map(|room| room.address.clone())
            .collect()
    }

    fn status(&self, room: &MeetingRoom) -> Option<RoomStatus> {
        self.statuses.get(&room.address.to_lowercase()).copied()
    }

    fn results(&self, cx: &App) -> Vec<MeetingRoom> {
        let RoomList::Loaded(rooms) = &self.rooms else {
            return Vec::new();
        };
        let free: Vec<MeetingRoom> = rooms
            .iter()
            .filter(|room| {
                self.picked
                    .iter()
                    .all(|other| other.address != room.address)
            })
            .cloned()
            .collect();
        let query = if self.ignore_text {
            String::new()
        } else {
            self.query_text(cx)
        };
        let mut results = match (query.is_empty(), self.browsing) {
            (true, false) => {
                return suggested_rooms(&free, &self.statuses, self.people, SUGGESTED_LIMIT);
            }
            (true, true) => free,
            (false, _) => matching_rooms(&free, &query),
        };
        if !self.browsing {
            results.truncate(RESULT_LIMIT);
        }
        results
    }

    fn on_query_event(
        &mut self,
        _: &Entity<InputState>,
        event: &InputEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            InputEvent::Change => {
                // A place filled in by the form opens no list.
                self.open = self.query.focus_handle(cx).is_focused(window);
                self.ignore_text = false;
                self.highlighted = None;
                self.scroll_to_top();
                self.check_shown(cx);
            }
            InputEvent::Focus => {
                self.open = true;
                if self.rooms == RoomList::Failed {
                    self.load_rooms(cx);
                }
                self.check_shown(cx);
            }
            InputEvent::Blur => self.close(),
            InputEvent::PressEnter { .. } => {}
        }
        cx.notify();
    }

    /// `scroll_to_item` alone moves the list only when it is drawn next, and a closed list is not
    /// drawn: until then the rooms in view would be looked for at the old position.
    fn scroll_to_top(&self) {
        self.list_scroll.scroll_to_item(0);
        self.list_scroll.set_offset(point(px(0.), px(0.)));
    }

    fn close(&mut self) {
        self.open = false;
        self.browsing = false;
        self.ignore_text = false;
        self.highlighted = None;
        self.scroll_to_top();
    }

    fn add(&mut self, room: MeetingRoom, window: &mut Window, cx: &mut Context<Self>) {
        self.picked.push(room);
        // Text kept while browsing can be a place of its own; a filter has done its job.
        if !self.ignore_text {
            self.query
                .update(cx, |input, cx| input.set_value("", window, cx));
        }
        self.close();
        self.check_shown(cx);
        cx.notify();
    }

    fn remove(&mut self, index: usize, cx: &mut Context<Self>) {
        if index < self.picked.len() {
            self.picked.remove(index);
            cx.notify();
        }
    }

    fn browse(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.browsing = true;
        self.ignore_text = true;
        self.open = true;
        self.highlighted = None;
        self.check_shown(cx);
        self.query.update(cx, |input, cx| input.focus(window, cx));
        cx.notify();
    }

    fn is_highlighted(&self, room: &MeetingRoom) -> bool {
        matches!(&self.highlighted, Some(Highlight::Room(address)) if *address == room.address)
    }

    /// "Browse all rooms" is offered below the rooms.
    fn offers_browse(&self, results: &[MeetingRoom]) -> bool {
        !self.browsing && !results.is_empty()
    }

    fn move_highlight(&mut self, delta: isize, cx: &mut Context<Self>) {
        let results = self.results(cx);
        let count = results.len() + usize::from(self.offers_browse(&results));
        if count == 0 {
            return;
        }
        let current = match self.highlighted {
            Some(Highlight::Browse) => Some(count - 1),
            _ => results.iter().position(|room| self.is_highlighted(room)),
        };
        let next = match current {
            None if delta > 0 => 0,
            None => count - 1,
            Some(current) => clamp_highlight(current, delta, count),
        };
        self.highlighted = Some(match results.get(next) {
            Some(room) => {
                self.list_scroll.scroll_to_item(next);
                Highlight::Room(room.address.clone())
            }
            None => Highlight::Browse,
        });
        self.check_shown(cx);
        cx.notify();
    }

    /// Enter takes only what was chosen with the arrow keys: typed text can be a place of its own.
    fn accept(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let results = self.results(cx);
        if self.highlighted == Some(Highlight::Browse) && self.offers_browse(&results) {
            self.browse(window, cx);
            return;
        }
        let room = results.into_iter().find(|room| self.is_highlighted(room));
        match room {
            Some(room) => self.add(room, window, cx),
            None => {
                self.close();
                cx.notify();
            }
        }
    }

    fn details(&self, room: &MeetingRoom, with_building: bool) -> Div {
        let status = self.status(room).map(|status| match status {
            RoomStatus::Available => (
                IconName::CircleCheck,
                theme::green(),
                tr("calls.meeting.room_available"),
            ),
            RoomStatus::Unavailable => (
                IconName::CircleX,
                theme::red_soft(),
                tr("calls.meeting.room_unavailable"),
            ),
        });
        h_flex()
            .gap(px(8.))
            .items_center()
            .text_size(px(DETAIL_SIZE))
            .text_color(theme::text_muted())
            .children(status.map(|(name, color, label)| {
                h_flex()
                    .flex_none()
                    .gap(px(3.))
                    .items_center()
                    .text_color(color)
                    .child(icon(name, 12., color))
                    .child(label)
            }))
            .children(room.capacity.map(|capacity| {
                h_flex()
                    .flex_none()
                    .gap(px(2.))
                    .items_center()
                    .child(icon(IconName::UserRound, 11., theme::text_muted()))
                    .child(capacity.to_string())
            }))
            .children(
                room.building
                    .clone()
                    .filter(|_| with_building)
                    .map(|building| div().min_w_0().truncate().child(building)),
            )
    }

    fn render_chip(&self, index: usize, room: &MeetingRoom, cx: &mut Context<Self>) -> AnyElement {
        h_flex()
            .id(("meeting-room-chip", index))
            .debug_selector(move || format!("{ROOM_FIELD_TAG}/chip/{index}"))
            .h(px(26.))
            .max_w_full()
            .min_w_0()
            .pl(px(8.))
            .pr(px(4.))
            .gap(px(6.))
            .items_center()
            .rounded(px(13.))
            .bg(theme::surface_raised())
            .child(icon(IconName::DoorOpen, 14., theme::accent_text()))
            .child(
                div()
                    .max_w(px(CHIP_NAME_MAX_WIDTH))
                    .truncate()
                    .text_size(theme::text_label())
                    .text_color(theme::text())
                    .child(room.name.clone()),
            )
            .child(self.details(room, false).flex_none())
            .child(
                div()
                    .id(("meeting-room-chip-remove", index))
                    .debug_selector(move || format!("{ROOM_FIELD_TAG}/chip/{index}/remove"))
                    .size(px(CHIP_REMOVE_SIZE))
                    .flex_none()
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded_full()
                    .cursor_pointer()
                    .hover(|button| button.bg(theme::row_hover()))
                    .child(icon(IconName::Close, 12., theme::text_muted()))
                    .on_click(cx.listener(move |this, _, _, cx| this.remove(index, cx))),
            )
            .into_any_element()
    }

    fn render_row(&self, index: usize, room: MeetingRoom, cx: &mut Context<Self>) -> AnyElement {
        let details = self.details(&room, true);
        let name = room.name.clone();
        h_flex()
            .id(("meeting-room", index))
            .debug_selector(move || room_row_selector(index))
            .px(px(6.))
            .h(px(ROW_HEIGHT))
            .flex_none()
            .gap(px(8.))
            .items_center()
            .rounded(px(6.))
            .cursor_pointer()
            .when(self.is_highlighted(&room), |row| {
                row.bg(theme::popup_hover())
            })
            .hover(|row| row.bg(theme::popup_hover()))
            .child(
                div()
                    .size(px(ICON_SIZE))
                    .flex_none()
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded_full()
                    .bg(theme::accent())
                    .child(icon(IconName::DoorOpen, 15., theme::on_accent())),
            )
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .child(
                        div()
                            .truncate()
                            .text_size(theme::text_label())
                            .text_color(theme::text())
                            .child(name),
                    )
                    .child(details),
            )
            .on_click(cx.listener(move |this, _, window, cx| {
                this.add(room.clone(), window, cx);
            }))
            .into_any_element()
    }

    fn render_popup(&self, cx: &mut Context<Self>) -> Option<Stateful<Div>> {
        if !self.open {
            return None;
        }
        let typed = !self.ignore_text && !self.query_text(cx).is_empty();
        let results = self.results(cx);
        let note = match &self.rooms {
            RoomList::Loading => Some(tr("calls.meeting.rooms_loading")),
            RoomList::Failed => Some(tr("calls.meeting.rooms_failed")),
            RoomList::Loaded(rooms) if rooms.is_empty() => Some(tr("calls.meeting.rooms_none")),
            // A typed place needs no room to match it.
            RoomList::Loaded(_) if results.is_empty() && !typed => {
                Some(tr("calls.meeting.rooms_none"))
            }
            RoomList::Loaded(_) if results.is_empty() => return None,
            RoomList::Loaded(_) => None,
        };
        if typed && note.is_some() {
            return None;
        }
        let label = (!results.is_empty()).then(|| {
            tr(if typed || self.browsing {
                "calls.meeting.rooms"
            } else {
                "calls.meeting.rooms_suggested"
            })
        });
        let browse = self.offers_browse(&results);
        let browse_highlighted = self.highlighted == Some(Highlight::Browse);
        let rows: Vec<AnyElement> = results
            .into_iter()
            .enumerate()
            .map(|(index, room)| self.render_row(index, room, cx))
            .collect();
        Some(
            v_flex()
                .id("meeting-room-popup")
                .debug_selector(|| ROOM_POPUP_TAG.into())
                .p(px(6.))
                .rounded(px(10.))
                .flyout_surface()
                .occlude()
                // Empty parts of the dialog take no focus, so the input does not blur there.
                .on_mouse_down_out(cx.listener(|this, _, _, cx| {
                    this.close();
                    cx.notify();
                }))
                .children(label.map(|label| {
                    div()
                        .px(px(6.))
                        .pb(px(4.))
                        .text_size(theme::text_caption())
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme::text_muted())
                        .child(label)
                }))
                .children(note.map(|note| {
                    div()
                        .p(px(6.))
                        .text_size(theme::text_small())
                        .text_color(theme::text_muted())
                        .child(note)
                }))
                .child(
                    v_flex()
                        .id("meeting-room-list")
                        .max_h(px(LIST_MAX_HEIGHT))
                        .overflow_y_scroll()
                        .track_scroll(&self.list_scroll)
                        .on_scroll_wheel(cx.listener(|_, _, _, cx| {
                            // The list has its new position only after this event.
                            let field = cx.entity();
                            cx.defer(move |cx| field.update(cx, Self::check_shown));
                        }))
                        .children(rows),
                )
                .when(browse, |popup| {
                    popup.child(
                        h_flex()
                            .id("meeting-room-browse")
                            .debug_selector(|| BROWSE_ROOMS_TAG.into())
                            .mt(px(4.))
                            .px(px(6.))
                            .h(px(32.))
                            .flex_none()
                            .gap(px(8.))
                            .items_center()
                            .rounded(px(6.))
                            .cursor_pointer()
                            .when(browse_highlighted, |row| row.bg(theme::popup_hover()))
                            .hover(|row| row.bg(theme::popup_hover()))
                            .text_size(theme::text_label())
                            .text_color(theme::text())
                            .child(icon(IconName::Building2, 15., theme::text_muted()))
                            .child(tr("calls.meeting.rooms_browse"))
                            .on_click(cx.listener(|this, _, window, cx| this.browse(window, cx))),
                    )
                }),
        )
    }
}

impl Render for RoomField {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let chips: Vec<AnyElement> = self
            .picked
            .iter()
            .enumerate()
            .map(|(index, room)| self.render_chip(index, room, cx))
            .collect();
        let focused =
            |this: &Self, window: &Window, cx: &App| this.query.focus_handle(cx).is_focused(window);
        v_flex()
            .relative()
            .w_full()
            .debug_selector(|| ROOM_FIELD_TAG.into())
            .on_prepaint({
                let field = cx.entity();
                move |bounds, _, cx| field.update(cx, |field, _| field.bounds = bounds)
            })
            .capture_action(cx.listener(|this, _: &Escape, _, cx| {
                // Otherwise Escape closes the whole dialog and loses the form.
                if this.open {
                    this.close();
                    cx.notify();
                    cx.stop_propagation();
                }
            }))
            .capture_action(cx.listener(move |this, _: &MoveUp, window, cx| {
                if focused(this, window, cx) && this.open {
                    this.move_highlight(-1, cx);
                    cx.stop_propagation();
                }
            }))
            .capture_action(cx.listener(move |this, _: &MoveDown, window, cx| {
                if focused(this, window, cx) && this.open {
                    this.move_highlight(1, cx);
                    cx.stop_propagation();
                }
            }))
            .capture_action(cx.listener(move |this, _: &Enter, window, cx| {
                if focused(this, window, cx) {
                    this.accept(window, cx);
                    cx.stop_propagation();
                }
            }))
            .capture_action(cx.listener(move |this, _: &Backspace, window, cx| {
                if focused(this, window, cx)
                    && this.query.read(cx).value().is_empty()
                    && !this.picked.is_empty()
                {
                    this.remove(this.picked.len() - 1, cx);
                    cx.stop_propagation();
                }
            }))
            .child(
                h_flex()
                    .w_full()
                    .min_h(px(36.))
                    .px(px(8.))
                    .py(px(4.))
                    .gap(px(8.))
                    .flex_wrap()
                    .items_center()
                    .children(chips)
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(INPUT_MIN_WIDTH))
                            .id("meeting-room-input")
                            // The input may still have the focus from before the list closed.
                            // Runs after the list's own outside click, which comes first.
                            .on_any_mouse_down(cx.listener(|this, _, _, cx| {
                                this.open = true;
                                cx.notify();
                            }))
                            .child(Input::new(&self.query).appearance(false).bordered(false)),
                    ),
            )
            .children((self.repeats && !self.picked.is_empty()).then(|| {
                div()
                    .px(px(8.))
                    .pb(px(6.))
                    .text_size(px(DETAIL_SIZE))
                    .text_color(theme::text_muted())
                    .child(tr("calls.meeting.rooms_series_hint"))
            }))
            .children(
                self.render_popup(cx)
                    .map(|popup| floating_list(self.bounds, popup)),
            )
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use chrono::Utc;
    use gpui_kit::test::TestWindowExt as _;
    use gpui_kit::{
        AnyWindowHandle, App, AppContext as _, Entity, Modifiers, TestAppContext,
        VisualTestContext, Window, WindowOptions, point, px,
    };
    use graph::MeetingRoom;
    use store::Store;

    use super::{BROWSE_ROOMS_TAG, Highlight, ROOM_FIELD_TAG, RoomField, STATUS_LIMIT};
    use crate::app_state::{AppState, Mode};
    use crate::call::{RoomList, RoomStatus};

    fn open(cx: &mut TestAppContext) -> (AnyWindowHandle, Entity<RoomField>) {
        cx.update(gpui_kit::init);
        let store = Arc::new(Store::open_in_memory().unwrap());
        let mode = Mode {
            demo: true,
            ..Default::default()
        };
        let opened = cx.update(|cx| {
            let app = cx.new(|_| AppState::new(store, mode));
            gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                cx.new(|cx| RoomField::new(app, window, cx))
            })
            .unwrap()
        });
        set_time(&opened.1, cx);
        opened
    }

    fn set_time(field: &Entity<RoomField>, cx: &mut TestAppContext) {
        let start = Utc::now();
        field.update(cx, |field, cx| {
            field.set_window(Some((start, start + chrono::Duration::minutes(30))), cx)
        });
        settle(cx);
    }

    fn settle(cx: &mut TestAppContext) {
        cx.run_until_parked();
        cx.executor()
            .advance_clock(std::time::Duration::from_millis(300));
        cx.run_until_parked();
    }

    fn names(rooms: &[MeetingRoom]) -> Vec<&str> {
        rooms.iter().map(|room| room.name.as_str()).collect()
    }

    #[gpui_kit::test]
    fn suggestions_are_free_rooms_and_browsing_lists_every_room(cx: &mut TestAppContext) {
        let (_, field) = open(cx);
        field.update(cx, |field, cx| {
            assert_eq!(names(&field.results(cx)), ["Aurora", "Basalt", "Delta"]);
            field.set_people(5, cx);
            assert_eq!(names(&field.results(cx)), ["Aurora", "Delta", "Fjord"]);
            field.browsing = true;
            assert_eq!(field.results(cx).len(), 6);
            let cedar = field.results(cx).remove(2);
            assert_eq!(field.status(&cedar), Some(RoomStatus::Unavailable));
        });
    }

    #[gpui_kit::test]
    fn another_time_drops_the_old_availability_until_it_is_checked(cx: &mut TestAppContext) {
        let (_, field) = open(cx);
        field.update(cx, |field, cx| {
            assert!(!field.statuses.is_empty());
            let start = Utc::now() + chrono::Duration::hours(3);
            field.set_window(Some((start, start + chrono::Duration::hours(1))), cx);
            assert!(field.statuses.is_empty());
        });
        settle(cx);
        field.update(cx, |field, cx| {
            assert!(!field.statuses.is_empty());
            field.set_window(None, cx);
            assert!(field.statuses.is_empty());
        });
    }

    /// Input events reach the field only once a window update has ended, so each step has one.
    fn step(
        handle: AnyWindowHandle,
        cx: &mut TestAppContext,
        act: impl FnOnce(&mut Window, &mut App),
    ) {
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            act(window, cx);
        })
        .unwrap();
        cx.run_until_parked();
    }

    fn focus(handle: AnyWindowHandle, field: &Entity<RoomField>, cx: &mut TestAppContext) {
        let query = field.read_with(cx, |field, _| field.query.clone());
        step(handle, cx, |window, cx| {
            query.update(cx, |input, cx| input.focus(window, cx))
        });
    }

    #[gpui_kit::test]
    fn typing_and_the_arrow_keys_pick_a_room_and_backspace_removes_it(cx: &mut TestAppContext) {
        let (handle, field) = open(cx);
        focus(handle, &field, cx);
        step(handle, cx, |window, cx| window.input("fjo", cx));
        step(handle, cx, |window, cx| window.press("down", cx));
        step(handle, cx, |window, cx| window.press("enter", cx));
        field.read_with(cx, |field, cx| {
            assert_eq!(names(field.picked()), ["Fjord"]);
            assert_eq!(field.typed_location(cx), None);
        });
        step(handle, cx, |window, cx| window.press("backspace", cx));
        field.read_with(cx, |field, _| assert!(field.picked().is_empty()));
    }

    #[gpui_kit::test]
    fn enter_keeps_typed_text_as_the_location(cx: &mut TestAppContext) {
        let (handle, field) = open(cx);
        focus(handle, &field, cx);
        // Matches a room, but none was chosen with the arrow keys.
        step(handle, cx, |window, cx| window.input("Aurora", cx));
        step(handle, cx, |window, cx| window.press("enter", cx));
        field.read_with(cx, |field, cx| {
            assert!(field.picked().is_empty());
            assert_eq!(field.typed_location(cx).as_deref(), Some("Aurora"));
        });
    }

    #[gpui_kit::test]
    fn a_click_outside_closes_the_list_and_one_in_the_input_opens_it_again(
        cx: &mut TestAppContext,
    ) {
        let (handle, field) = open(cx);
        let mut visual = VisualTestContext::from_window(handle, cx);
        let mut click = |tag: &'static str, below: f32| {
            let bounds = visual.debug_bounds(tag).expect(tag);
            let target = point(bounds.center().x, bounds.center().y + px(below));
            visual.simulate_click(target, Modifiers::default());
            visual.run_until_parked();
            field.read_with(&visual, |field, _| field.open)
        };
        assert!(click(ROOM_FIELD_TAG, 0.));
        // Below the list, where nothing takes the focus.
        assert!(!click(ROOM_FIELD_TAG, 400.));
        assert!(click(ROOM_FIELD_TAG, 0.));
        assert!(click(BROWSE_ROOMS_TAG, 0.));
        assert!(!click("new-meeting/room/row/1", 0.));
        field.read_with(cx, |field, _| assert_eq!(names(field.picked()), ["Basalt"]));
    }

    #[gpui_kit::test]
    fn the_highlight_stays_on_its_room_when_the_availability_reorders_the_list(
        cx: &mut TestAppContext,
    ) {
        let (_, field) = open(cx);
        field.update(cx, |field, cx| {
            field.open = true;
            field.move_highlight(1, cx);
            assert_eq!(
                field.highlighted,
                Some(Highlight::Room("room-aurora@example.com".into()))
            );
            field
                .statuses
                .insert("room-aurora@example.com".into(), RoomStatus::Unavailable);
            assert_eq!(names(&field.results(cx)), ["Basalt", "Delta", "Ember"]);
        });
    }

    #[gpui_kit::test]
    fn escape_closes_the_list_first(cx: &mut TestAppContext) {
        let (handle, field) = open(cx);
        focus(handle, &field, cx);
        step(handle, cx, |window, cx| window.input("Lobby", cx));
        field.update(cx, |field, _| field.open = true);
        step(handle, cx, |window, cx| window.press("escape", cx));
        field.read_with(cx, |field, cx| {
            assert!(!field.open);
            assert_eq!(field.typed_location(cx).as_deref(), Some("Lobby"));
        });
    }

    #[gpui_kit::test]
    fn browsing_shows_every_room_and_keeps_the_typed_text(cx: &mut TestAppContext) {
        let (handle, field) = open(cx);
        focus(handle, &field, cx);
        step(handle, cx, |window, cx| window.input("aur", cx));
        field.read_with(cx, |field, cx| assert_eq!(field.results(cx).len(), 1));
        step(handle, cx, |window, cx| {
            field.update(cx, |field, cx| field.browse(window, cx))
        });
        field.read_with(cx, |field, cx| {
            assert_eq!(field.results(cx).len(), 6);
            assert_eq!(field.typed_location(cx).as_deref(), Some("aur"));
        });
        step(handle, cx, |window, cx| window.input("o", cx));
        field.read_with(cx, |field, cx| {
            assert_eq!(names(&field.results(cx)), ["Aurora"])
        });
    }

    #[gpui_kit::test]
    fn a_picked_room_that_was_not_asked_yet_is_checked(cx: &mut TestAppContext) {
        let (handle, field) = open(cx);
        field.update(cx, |field, _| {
            field.asked.remove("room-cedar@example.com");
            field.statuses.remove("room-cedar@example.com");
        });
        step(handle, cx, |window, cx| {
            field.update(cx, |field, cx| {
                let RoomList::Loaded(rooms) = &field.rooms else {
                    panic!("no rooms");
                };
                field.add(rooms[2].clone(), window, cx);
            })
        });
        settle(cx);
        field.read_with(cx, |field, _| {
            assert_eq!(
                field.status(&field.picked[0]),
                Some(RoomStatus::Unavailable)
            );
        });
    }

    /// More rooms than two batches.
    fn many_rooms(field: &Entity<RoomField>, cx: &mut TestAppContext) -> usize {
        let count = STATUS_LIMIT * 2 + 1;
        field.update(cx, |field, cx| {
            field.rooms = RoomList::Loaded(
                (0..count)
                    .map(|index| MeetingRoom {
                        name: format!("Many {index}"),
                        address: format!("many-{index}@example.com"),
                        capacity: None,
                        building: None,
                    })
                    .collect(),
            );
            field.check_rooms(cx);
        });
        settle(cx);
        count
    }

    fn is_checked(field: &Entity<RoomField>, index: usize, cx: &TestAppContext) -> bool {
        field.read_with(cx, |field, _| {
            field
                .statuses
                .contains_key(&format!("many-{index}@example.com"))
        })
    }

    #[gpui_kit::test]
    fn scrolling_checks_later_rooms_batch_by_batch(cx: &mut TestAppContext) {
        let (handle, field) = open(cx);
        let count = many_rooms(&field, cx);
        focus(handle, &field, cx);
        step(handle, cx, |window, cx| {
            field.update(cx, |field, cx| field.browse(window, cx))
        });
        settle(cx);
        assert!(is_checked(&field, STATUS_LIMIT - 1, cx));
        assert!(!is_checked(&field, STATUS_LIMIT, cx));

        let mut visual = VisualTestContext::from_window(handle, cx);
        let row = visual.debug_bounds("new-meeting/room/row/1").unwrap();
        visual.simulate_event(gpui_kit::ScrollWheelEvent {
            position: row.center(),
            delta: gpui_kit::ScrollDelta::Pixels(point(px(0.), px(-1_000_000.))),
            ..Default::default()
        });
        settle(cx);
        assert!(is_checked(&field, count - 1, cx));
    }

    #[gpui_kit::test]
    fn a_list_closed_while_scrolled_checks_its_first_rooms_for_a_new_time(cx: &mut TestAppContext) {
        let (handle, field) = open(cx);
        many_rooms(&field, cx);
        focus(handle, &field, cx);
        step(handle, cx, |window, cx| {
            field.update(cx, |field, cx| field.browse(window, cx))
        });
        let mut visual = VisualTestContext::from_window(handle, cx);
        let row = visual.debug_bounds("new-meeting/room/row/1").unwrap();
        visual.simulate_event(gpui_kit::ScrollWheelEvent {
            position: row.center(),
            delta: gpui_kit::ScrollDelta::Pixels(point(px(0.), px(-1_000_000.))),
            ..Default::default()
        });
        settle(cx);
        field.update(cx, |field, cx| {
            assert!(field.list_scroll.offset().y < px(0.));
            field.close();
            let start = Utc::now() + chrono::Duration::hours(5);
            field.set_window(Some((start, start + chrono::Duration::hours(1))), cx);
        });
        settle(cx);
        assert!(is_checked(&field, 0, cx));
    }

    #[gpui_kit::test]
    fn the_up_key_checks_the_last_room_it_jumps_to(cx: &mut TestAppContext) {
        let (handle, field) = open(cx);
        let count = many_rooms(&field, cx);
        focus(handle, &field, cx);
        step(handle, cx, |window, cx| {
            field.update(cx, |field, cx| field.browse(window, cx))
        });
        settle(cx);
        assert!(!is_checked(&field, count - 1, cx));
        step(handle, cx, |window, cx| window.press("up", cx));
        settle(cx);
        assert!(is_checked(&field, count - 1, cx));
    }

    #[gpui_kit::test]
    fn a_new_time_checks_the_later_room_that_is_filtered(cx: &mut TestAppContext) {
        let (handle, field) = open(cx);
        let count = many_rooms(&field, cx);
        focus(handle, &field, cx);
        let last = format!("Many {}", count - 1);
        step(handle, cx, |window, cx| window.input(&last, cx));
        settle(cx);
        assert!(is_checked(&field, count - 1, cx));
        field.update(cx, |field, cx| {
            let start = Utc::now() + chrono::Duration::hours(5);
            field.set_window(Some((start, start + chrono::Duration::hours(1))), cx);
        });
        assert!(!is_checked(&field, count - 1, cx));
        settle(cx);
        assert!(is_checked(&field, count - 1, cx));
    }

    #[gpui_kit::test]
    fn the_arrow_keys_and_enter_open_the_full_list(cx: &mut TestAppContext) {
        let (handle, field) = open(cx);
        focus(handle, &field, cx);
        field.update(cx, |field, _| field.open = true);
        for _ in 0..4 {
            step(handle, cx, |window, cx| window.press("down", cx));
        }
        field.read_with(cx, |field, _| {
            assert_eq!(field.highlighted, Some(Highlight::Browse))
        });
        step(handle, cx, |window, cx| window.press("enter", cx));
        field.read_with(cx, |field, cx| {
            assert!(field.open && field.browsing);
            assert_eq!(field.results(cx).len(), 6);
        });
        step(handle, cx, |window, cx| window.press("down", cx));
        step(handle, cx, |window, cx| window.press("enter", cx));
        field.read_with(cx, |field, _| assert_eq!(names(field.picked()), ["Aurora"]));
    }
}
