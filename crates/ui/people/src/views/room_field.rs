//! "Add a room or location" of a new meeting: rooms of the organization with their
//! availability and size, or any typed place.

use chrono::{DateTime, Utc};
use gpui_kit::assets::IconName;
use gpui_kit::component::input::{
    Backspace, Enter, Input, InputEvent, InputState, MoveDown, MoveUp,
};
use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use graph::MeetingRoom;

use super::new_chat::{CHIP_REMOVE_SIZE, INPUT_MIN_WIDTH};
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
    highlighted: Option<usize>,
    list_scroll: ScrollHandle,
    load: Option<Task<()>>,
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
            highlighted: None,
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

    pub fn set_people(&mut self, people: usize, cx: &mut Context<Self>) {
        if self.people != people {
            self.people = people;
            cx.notify();
        }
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

    /// Asks again for every room. The answer for another time is dropped at once, so a room
    /// never shows as free for a time it was not checked for.
    fn check_rooms(&mut self, cx: &mut Context<Self>) {
        self.statuses.clear();
        self.check = None;
        cx.notify();
        let (RoomList::Loaded(rooms), Some((start, end))) = (&self.rooms, self.window) else {
            return;
        };
        let mut addresses: Vec<String> = self
            .picked
            .iter()
            .chain(rooms)
            .map(|room| room.address.clone())
            .collect();
        let mut seen = std::collections::HashSet::new();
        addresses.retain(|address| seen.insert(address.clone()));
        addresses.truncate(STATUS_LIMIT);
        if addresses.is_empty() {
            return;
        }
        let app = self.app.clone();
        self.check = Some(cx.spawn(async move |this, cx| {
            // The time changes with every typed digit.
            cx.background_executor()
                .timer(std::time::Duration::from_millis(250))
                .await;
            let answer = app.update(cx, |state, _| state.room_statuses(addresses, start, end));
            if let Ok(statuses) = answer.await {
                this.update(cx, |field, cx| {
                    field.statuses = statuses;
                    cx.notify();
                })
                .ok();
            }
        }));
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
        let query = self.query_text(cx);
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
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            InputEvent::Change => {
                self.open = true;
                self.highlighted = None;
            }
            InputEvent::Focus => {
                self.open = true;
                if self.rooms == RoomList::Failed {
                    self.load_rooms(cx);
                }
            }
            InputEvent::Blur => self.close(),
            InputEvent::PressEnter { .. } => {}
        }
        cx.notify();
    }

    fn close(&mut self) {
        self.open = false;
        self.browsing = false;
        self.highlighted = None;
    }

    fn add(&mut self, room: MeetingRoom, window: &mut Window, cx: &mut Context<Self>) {
        self.picked.push(room);
        self.query
            .update(cx, |input, cx| input.set_value("", window, cx));
        self.close();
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
        self.open = true;
        self.highlighted = None;
        self.query.update(cx, |input, cx| input.focus(window, cx));
        cx.notify();
    }

    fn move_highlight(&mut self, delta: isize, cx: &mut Context<Self>) {
        let count = self.results(cx).len();
        if count == 0 {
            return;
        }
        let next = match self.highlighted {
            None if delta > 0 => 0,
            None => count - 1,
            Some(current) => clamp_highlight(current, delta, count),
        };
        self.highlighted = Some(next);
        self.list_scroll.scroll_to_item(next);
        cx.notify();
    }

    /// Enter picks only a room chosen with the arrow keys: typed text can be a place of its own.
    fn accept(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let room = self
            .highlighted
            .and_then(|index| self.results(cx).into_iter().nth(index));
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
                    .text_size(px(13.))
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
            .when(self.highlighted == Some(index), |row| {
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
                            .text_size(px(13.))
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
        let typed = !self.query_text(cx).is_empty();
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
        let browse = !self.browsing && !results.is_empty();
        let rows: Vec<AnyElement> = results
            .into_iter()
            .enumerate()
            .map(|(index, room)| self.render_row(index, room, cx))
            .collect();
        Some(
            v_flex()
                .id("meeting-room-popup")
                .debug_selector(|| ROOM_POPUP_TAG.into())
                .absolute()
                .top(relative(1.))
                .left_0()
                .w_full()
                .mt(px(4.))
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
                        .text_size(px(11.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme::text_muted())
                        .child(label)
                }))
                .children(note.map(|note| {
                    div()
                        .p(px(6.))
                        .text_size(px(12.))
                        .text_color(theme::text_muted())
                        .child(note)
                }))
                .child(
                    v_flex()
                        .id("meeting-room-list")
                        .max_h(px(LIST_MAX_HEIGHT))
                        .overflow_y_scroll()
                        .track_scroll(&self.list_scroll)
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
                            .hover(|row| row.bg(theme::popup_hover()))
                            .text_size(px(13.))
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
            .children(
                self.render_popup(cx)
                    .map(|popup| deferred(popup).with_priority(gpui_kit::base::POPUP_PRIORITY)),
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

    use super::{BROWSE_ROOMS_TAG, ROOM_FIELD_TAG, RoomField};
    use crate::app_state::{AppState, Mode};
    use crate::call::RoomStatus;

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
}
