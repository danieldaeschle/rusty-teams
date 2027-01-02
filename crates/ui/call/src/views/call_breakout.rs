//! The breakout rooms of the organizer and the managers of the rooms: create, fill, open and close
//! them in the call, or set them up before the meeting in a dialog of the calendar.

use std::time::Duration;

use app_call_model::breakout_board::{BreakoutBoard, assignable, random_groups};
use app_ui_kit::key_stops::with_stops_in_view;
use app_ui_kit::spoken::{SpokenControl as _, counted, joined, read_heading, read_text};
use calling::breakout_rooms::MOST_ROOMS;
use calling::{BreakoutRoom, MeetingTarget, RoomPerson, RoomSettings, RoomsRequest};
use chatsvc::CalendarEvent;
use gpui_kit::assets::IconName;
use gpui_kit::component::WindowExt as _;
use gpui_kit::component::dialog::Dialog;
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::{
    Disableable as _, Sizable as _,
    button::{Button, ButtonVariants as _},
    checkbox::Checkbox,
    h_flex,
    input::{Input, InputEvent, InputState},
    menu::{DropdownMenu as _, PopupMenu, PopupMenuItem},
    radio::Radio,
    switch::Switch,
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::avatar::person_avatar;
use super::call_toolbar::{more_for, on_tool_click, reached_by_tab, tool_face};
use super::call_view::side_panel;
use super::camera_menu::MENU_WIDTH;
use super::scroll_edge::with_top_edge;
use super::widgets::icon;
use crate::app_state::AppState;
use crate::call::{InvitedPeople, TileState, planned_rooms_target};
use crate::i18n::{tr, tr_with};
use crate::theme;

const SCROLL_DIVIDER: &str = "shell/islands/main/call-breakout/divider-scroll";
const SIDE: f32 = 20.;
const ROW_HEIGHT: f32 = 40.;
const AVATAR_SIZE: f32 = 24.;
const FIRST_COUNT: usize = 2;
const DIALOG_WIDTH: f32 = 480.;
const DIALOG_HEIGHT: f32 = 440.;
/// The title of the dialog and the space around it, which a small window has to hold as well.
const DIALOG_CHROME: f32 = 140.;
/// The time limits on offer, in minutes.
const LIMITS: [u32; 9] = [5, 10, 15, 20, 30, 45, 60, 90, 120];

#[derive(Debug, Clone, PartialEq)]
enum Page {
    Rooms,
    Settings(RoomSettings),
    Rename(BreakoutRoom),
    Announce,
    Delete(BreakoutRoom),
    DeleteAll,
}

/// The rooms of a meeting that did not start. Nothing in the app needs them once the dialog closes.
struct PlannedRooms {
    event: CalendarEvent,
    target: MeetingTarget,
    board: BreakoutBoard,
    invited: Option<InvitedPeople>,
    invited_failed: bool,
    invited_loading: bool,
    /// Whether the meeting ran when it was last looked at.
    ran: bool,
    /// The dialog keeps the keyboard with it when a page takes its focused button away.
    focus: FocusHandle,
    _watch: Task<()>,
    _focus_lost: Subscription,
}

/// How often an open dialog asks whether the meeting started.
const START_CHECK: Duration = Duration::from_secs(30);

pub struct BreakoutPanel {
    app: Entity<AppState>,
    /// `None` shows the rooms of the live call.
    planned: Option<PlannedRooms>,
    page: Page,
    count: usize,
    automatic: bool,
    /// Whether the settings page offers the presenters who can manage the rooms.
    with_managers: bool,
    text: Entity<InputState>,
    scroll: ScrollHandle,
    settings_scroll: ScrollHandle,
    _subscriptions: Vec<Subscription>,
}

pub fn breakout_button(app: &Entity<AppState>, open: bool) -> Stateful<Div> {
    let app = app.clone();
    let title = tr("calls.breakout.title");
    let button = tool_face(
        "call-breakout",
        IconName::DoorOpen,
        tr("calls.breakout.tool"),
        open,
    );
    let button = button.aria_toggled(Toggled::from(open));
    on_tool_click(
        reached_by_tab(button),
        title.into(),
        move |_, window, cx| toggle_breakout_panel(&app, window, cx),
    )
}

pub fn toggle_breakout_panel(app: &Entity<AppState>, window: &mut Window, cx: &mut App) {
    if app.read(cx).breakout_panel.is_some() {
        app.update(cx, |state, cx| state.close_breakout_rooms(cx));
        return;
    }
    let panel_app = app.clone();
    let panel = cx.new(|cx| BreakoutPanel::new(panel_app, window, cx));
    app.update(cx, |state, cx| state.open_breakout_rooms(panel.into(), cx));
}

/// Opens the rooms of an own meeting from the calendar.
pub fn open_planned_rooms(
    app: &Entity<AppState>,
    event: CalendarEvent,
    window: &mut Window,
    cx: &mut App,
) {
    let Some(target) = planned_rooms_target(&event, chrono::Utc::now()) else {
        return;
    };
    let panel_app = app.clone();
    let panel = cx.new(|cx| {
        let mut panel = BreakoutPanel::new(panel_app, window, cx);
        let focus = cx.focus_handle();
        panel.planned = Some(PlannedRooms {
            event,
            target,
            board: BreakoutBoard::default(),
            invited: None,
            invited_failed: false,
            invited_loading: false,
            ran: false,
            focus,
            _watch: BreakoutPanel::watch_start(cx),
            _focus_lost: cx.on_focus_lost(window, |this, window, cx| {
                if let Some(planned) = &this.planned {
                    window.focus(&planned.focus, cx);
                }
            }),
        });
        panel.request(RoomsRequest::Load, cx);
        panel
    });
    window.open_dialog(cx, move |dialog: Dialog, _, _| {
        dialog
            .title(tr("calls.breakout.title"))
            .w(px(DIALOG_WIDTH))
            .child(panel.clone())
            // Enter in the name of a room saves the name and nothing else.
            .on_ok(|_, _, _| false)
    });
}

/// How many people each room gets: the fewest and the most.
fn people_per_room(people: usize, rooms: usize) -> (usize, usize) {
    let rooms = rooms.max(1);
    (people / rooms, people.div_ceil(rooms))
}

fn automatic_label(people: usize, rooms: usize) -> String {
    let (fewest, most) = people_per_room(people, rooms);
    if fewest != most {
        return tr_with(
            "calls.breakout.assign_range",
            &[("min", &fewest.to_string()), ("max", &most.to_string())],
        );
    }
    let key = match fewest {
        1 => "calls.breakout.assign_one",
        2..=4 => "calls.breakout.assign_few",
        _ => "calls.breakout.assign_many",
    };
    tr_with(key, &[("count", &fewest.to_string())])
}

fn limit_label(minutes: u32) -> String {
    format!("{}:{:02}", minutes / 60, minutes % 60)
}

fn room_names(rooms: std::ops::RangeInclusive<usize>) -> Vec<String> {
    rooms
        .map(|number| {
            tr_with(
                "calls.breakout.default_name",
                &[("number", &number.to_string())],
            )
        })
        .collect()
}

fn muted(text: String) -> Stateful<Div> {
    read_text(text.clone(), text)
        .text_size(theme::text_label())
        .text_color(theme::text_muted())
}

fn heading(text: String) -> Stateful<Div> {
    read_heading(text.clone(), text)
        .text_size(theme::text_label())
        .font_weight(FontWeight::SEMIBOLD)
}

fn page_body() -> Div {
    v_flex().w_full().px(px(SIDE)).py(px(12.)).gap(px(12.))
}

impl BreakoutPanel {
    pub fn new(app: Entity<AppState>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let text = cx.new(|cx| InputState::new(window, cx));
        let subscriptions = vec![
            cx.observe(&app, |this, _, cx| this.follow_control(cx)),
            cx.subscribe_in(
                &text,
                window,
                |this, _, event: &InputEvent, _, cx| match event {
                    InputEvent::PressEnter { .. } => this.submit_text(cx),
                    InputEvent::Change => cx.notify(),
                    _ => {}
                },
            ),
        ];
        BreakoutPanel {
            app,
            planned: None,
            page: Page::Rooms,
            count: FIRST_COUNT,
            automatic: true,
            with_managers: false,
            text,
            scroll: ScrollHandle::new(),
            settings_scroll: ScrollHandle::new(),
            _subscriptions: subscriptions,
        }
    }

    fn watch_start(cx: &mut Context<Self>) -> Task<()> {
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(START_CHECK).await;
                let checked = this.update(cx, |this, cx| {
                    this.ask_whether_it_runs(cx);
                    let board = this.planned.as_ref().map(|planned| &planned.board);
                    // Open rooms hide the page, and only the service knows when they close.
                    if board.is_some_and(|board| !board.open_rooms().is_empty()) {
                        this.request(RoomsRequest::Load, cx);
                    }
                });
                if checked.is_err() {
                    return;
                }
            }
        })
    }

    fn ask_whether_it_runs(&self, cx: &mut Context<Self>) {
        if let Some(planned) = &self.planned {
            let thread = planned.target.thread_id.clone();
            self.app
                .update(cx, |state, cx| state.fetch_live_meeting(&thread, cx));
        }
    }

    /// The rooms may have changed inside the meeting, so they are read again when it ends.
    fn follow_meeting(&mut self, cx: &mut Context<Self>) {
        let Some(planned) = self.planned.as_mut() else {
            return;
        };
        let runs = (self.app.read(cx)).is_meeting_running(&planned.target.thread_id);
        let ended = std::mem::replace(&mut planned.ran, runs) && !runs;
        if ended {
            planned.board.outdate();
            self.request(RoomsRequest::Load, cx);
        }
    }

    /// A page that was open before somebody else took over shows their rooms wrong.
    fn follow_control(&mut self, cx: &mut Context<Self>) {
        cx.notify();
        self.follow_meeting(cx);
        let state = self.app.read(cx);
        let Some(call) = state.call.as_ref().filter(|_| self.planned.is_none()) else {
            return;
        };
        let controls = call.model.controls_rooms();
        let board = &call.model.breakout_board;
        if !controls || board.outdated {
            self.page = Page::Rooms;
        }
        if controls && board.outdated && board.running.is_none() {
            self.request(RoomsRequest::Load, cx);
        }
    }

    fn show(&mut self, page: Page, window: &mut Window, cx: &mut Context<Self>) {
        let start = match &page {
            Page::Rename(room) => Some(room.name.clone()),
            Page::Announce => Some(String::new()),
            _ => None,
        };
        if let Some(start) = start {
            self.text.update(cx, |input, cx| {
                input.set_value(start, window, cx);
                input.focus(window, cx);
            });
        }
        if let Page::Settings(settings) = &page {
            self.with_managers = !settings.managers().is_empty();
        }
        self.page = page;
        cx.notify();
    }

    fn board<'a>(&'a self, cx: &'a App) -> Option<&'a BreakoutBoard> {
        match &self.planned {
            Some(planned) => Some(&planned.board),
            None => {
                let call = self.app.read(cx).call.as_ref()?;
                Some(&call.model.breakout_board)
            }
        }
    }

    /// Everybody who can be sent to a room.
    fn people(&self, cx: &App) -> Vec<(RoomPerson, String)> {
        let Some(planned) = &self.planned else {
            let call = self.app.read(cx).call.as_ref();
            return call.map_or_else(Vec::new, |call| assignable(&call.model));
        };
        let managers = planned.board.loaded.as_ref();
        let managers = managers.map_or_else(Vec::new, |loaded| loaded.settings.managers());
        let invited = planned.invited.iter().flat_map(|people| &people.assignable);
        invited
            .filter(|(person, _)| managers.iter().all(|manager| manager.mri != person.mri))
            .cloned()
            .collect()
    }

    fn name_of(&self, person: &RoomPerson, cx: &App) -> String {
        let someone = || tr("calls.model.someone");
        if let Some(planned) = &self.planned {
            let name = (planned.invited.as_ref()).and_then(|people| people.name(&person.mri));
            return name
                .or(person.upn.as_deref())
                .map_or_else(someone, str::to_owned);
        }
        let Some(call) = self.app.read(cx).call.as_ref() else {
            return someone();
        };
        if call.model.own_mri.as_deref() == Some(person.mri.as_str()) {
            return tr("common.you");
        }
        let tile = (call.model.tiles.iter()).find(|tile| tile.mri == person.mri);
        tile.map_or_else(someone, |tile| tile.name.clone())
    }

    /// Like Teams: once the meeting runs, or its rooms are open, they are managed inside it.
    fn has_started(&self, cx: &App) -> bool {
        self.planned.as_ref().is_some_and(|planned| {
            let app = self.app.read(cx);
            app.is_meeting_running(&planned.target.thread_id)
                || !planned.board.open_rooms().is_empty()
        })
    }

    fn request_planned(&mut self, request: RoomsRequest, cx: &mut Context<Self>) {
        if request != RoomsRequest::Load && self.has_started(cx) {
            return;
        }
        self.ask_whether_it_runs(cx);
        let Some(planned) = self.planned.as_mut() else {
            return;
        };
        if !planned.board.start(&request) {
            return;
        }
        if request == RoomsRequest::Load && planned.invited.is_none() && !planned.invited_loading {
            planned.invited_loading = true;
            planned.invited_failed = false;
            let app = self.app.read(cx);
            let answer = app.event_invited_people(planned.target.clone(), &planned.event);
            cx.spawn(async move |this, cx| {
                let people = answer.await.ok().and_then(Result::ok);
                this.update(cx, |this, cx| {
                    if let Some(planned) = this.planned.as_mut() {
                        planned.invited_loading = false;
                        planned.invited_failed = people.is_none();
                        planned.invited = people;
                    }
                    cx.notify();
                })
                .ok();
            })
            .detach();
        }
        let rooms = planned.board.loaded.clone();
        let app = self.app.read(cx);
        let answer = app.event_rooms(planned.target.clone(), request, rooms);
        cx.spawn(async move |this, cx| {
            let cancelled = || Err(tr("calendar.dialog.request_cancelled"));
            let rooms = answer.await.unwrap_or_else(|_| cancelled());
            this.update(cx, |this, cx| {
                let mut outdated = false;
                if let Some(planned) = this.planned.as_mut() {
                    planned.board.settle(rooms);
                    outdated = planned.board.outdated;
                }
                // The meeting ended while this was on its way, so the load it asked for was refused.
                if outdated {
                    this.request(RoomsRequest::Load, cx);
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn request(&mut self, request: RoomsRequest, cx: &mut Context<Self>) {
        self.page = Page::Rooms;
        if self.planned.is_some() {
            self.request_planned(request, cx);
            cx.notify();
            return;
        }
        self.app
            .update(cx, |state, cx| state.request_breakout_rooms(request, cx));
        cx.notify();
    }

    fn submit_text(&mut self, cx: &mut Context<Self>) {
        let text = self.text.read(cx).value().trim().to_owned();
        if text.is_empty() {
            return;
        }
        match self.page.clone() {
            Page::Rename(mut room) => {
                room.name = text;
                self.request(RoomsRequest::Change(vec![room]), cx);
            }
            Page::Announce => {
                let rooms = self.open_targets(cx);
                self.request(
                    RoomsRequest::Announce {
                        rooms,
                        message: text,
                    },
                    cx,
                );
            }
            _ => {}
        }
    }

    fn open_targets(&self, cx: &App) -> Vec<MeetingTarget> {
        let open = self
            .board(cx)
            .map(|board| board.open_rooms())
            .unwrap_or_default();
        open.into_iter().map(|room| room.target.clone()).collect()
    }

    fn create(&mut self, cx: &mut Context<Self>) {
        let people = self.people(cx).into_iter();
        let people: Vec<RoomPerson> = people.map(|(person, _)| person).collect();
        let people = if self.automatic {
            random_groups(people, self.count)
        } else {
            Vec::new()
        };
        let names = room_names(1..=self.count);
        self.request(RoomsRequest::Create { names, people }, cx);
    }

    fn create_page(&self, people: usize, cx: &Context<Self>) -> AnyElement {
        let step = |id: &'static str, icon, by: isize, enabled: bool, cx: &Context<Self>| {
            Button::new(id)
                .accessibility_label(format!("{} {by:+}", tr("calls.breakout.tool")))
                .icon(icon)
                .ghost()
                .small()
                .disabled(!enabled)
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.count = this.count.saturating_add_signed(by).clamp(1, MOST_ROOMS);
                    cx.notify();
                }))
        };
        // Without invited people there is nobody to spread.
        let nobody = self.planned.is_some() && people == 0;
        let (count, automatic) = (self.count, self.automatic && !nobody);
        page_body()
            .child(muted(tr("calls.breakout.intro")))
            .child(
                h_flex()
                    .w_full()
                    .items_center()
                    .justify_between()
                    .gap(px(8.))
                    .child(heading(tr("calls.breakout.how_many")).flex_1().min_w_0())
                    .child(
                        h_flex()
                            .flex_none()
                            .items_center()
                            .gap(px(4.))
                            .child(step("rooms-fewer", IconName::Minus, -1, count > 1, cx))
                            .child(
                                div()
                                    .id("rooms-count")
                                    .text_reading(counted(&tr("calls.breakout.tool"), count))
                                    .w(px(28.))
                                    .text_center()
                                    .text_size(theme::text_label())
                                    .child(count.to_string()),
                            )
                            .child(step(
                                "rooms-more",
                                IconName::Plus,
                                1,
                                count < MOST_ROOMS,
                                cx,
                            )),
                    ),
            )
            .child(
                Radio::new("rooms-automatic")
                    .checked(automatic)
                    .label(automatic_label(people, count))
                    .disabled(nobody)
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.automatic = true;
                        cx.notify();
                    })),
            )
            .child(
                Radio::new("rooms-manual")
                    .checked(!automatic)
                    .label(tr("calls.breakout.assign_manually"))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.automatic = false;
                        cx.notify();
                    })),
            )
            .child(
                Button::new("rooms-create")
                    .label(tr("calls.breakout.create"))
                    .primary()
                    .on_click(cx.listener(|this, _, _, cx| this.create(cx))),
            )
            .into_any_element()
    }

    fn text_page(&self, title: String, action: String, cx: &Context<Self>) -> AnyElement {
        let empty = self.text.read(cx).value().trim().is_empty();
        page_body()
            .child(heading(title.clone()))
            .child(Input::new(&self.text).aria_label(title))
            .child(
                self.answers(
                    Button::new("rooms-text-save")
                        .label(action)
                        .primary()
                        .small()
                        .disabled(empty)
                        .on_click(cx.listener(|this, _, _, cx| this.submit_text(cx))),
                    cx,
                ),
            )
            .into_any_element()
    }

    fn answers(&self, action: Button, cx: &Context<Self>) -> Div {
        h_flex()
            .w_full()
            .justify_end()
            .gap(px(8.))
            .child(
                Button::new("rooms-page-cancel")
                    .label(tr("common.cancel"))
                    .ghost()
                    .small()
                    .on_click(
                        cx.listener(|this, _, window, cx| this.show(Page::Rooms, window, cx)),
                    ),
            )
            .child(action)
    }

    fn delete_page(
        &self,
        question: String,
        detail: Option<String>,
        request: RoomsRequest,
        cx: &Context<Self>,
    ) -> AnyElement {
        page_body()
            .child(heading(question))
            .children(detail.map(muted))
            .child(
                self.answers(
                    Button::new("rooms-delete")
                        .label(tr("calls.breakout.delete"))
                        .danger()
                        .small()
                        .on_click(
                            cx.listener(move |this, _, _, cx| this.request(request.clone(), cx)),
                        ),
                    cx,
                ),
            )
            .into_any_element()
    }

    fn settings_page(&self, settings: &RoomSettings, cx: &Context<Self>) -> AnyElement {
        let toggle = |id: &'static str,
                      label: &str,
                      on: bool,
                      set: fn(&mut RoomSettings, bool),
                      cx: &Context<Self>| {
            h_flex()
                .w_full()
                .gap(px(12.))
                .items_center()
                .justify_between()
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_size(theme::text_label())
                        .child(tr(label)),
                )
                .child(
                    Switch::new(id)
                        .checked(on)
                        .accessibility_label(tr(label))
                        .on_click(cx.listener(move |this, checked: &bool, _, cx| {
                            if let Page::Settings(settings) = &mut this.page {
                                set(settings, *checked);
                            }
                            cx.notify();
                        })),
                )
        };
        let panel = cx.entity();
        let minutes = settings.minutes;
        let limit = Button::new("rooms-limit")
            .accessibility_label(joined([
                tr("calls.breakout.time_limit"),
                limit_label(minutes),
            ]))
            .label(limit_label(minutes))
            .icon(IconName::Timer)
            .small()
            .dropdown_menu_with_anchor(Anchor::TopRight, move |mut popup, _, _| {
                for limit in LIMITS {
                    let panel = panel.clone();
                    popup = popup.item(
                        PopupMenuItem::new(limit_label(limit))
                            .checked(limit == minutes)
                            .on_click(move |_, _, cx| {
                                panel.update(cx, |this, cx| {
                                    if let Page::Settings(settings) = &mut this.page {
                                        settings.minutes = limit;
                                    }
                                    cx.notify();
                                })
                            }),
                    );
                }
                popup
            });
        let saved = settings.clone();
        let managers = self.managers_section(settings, cx);
        page_body()
            .child(heading(tr("calls.breakout.settings")))
            .children(managers)
            .child(toggle(
                "rooms-choose-own",
                "calls.breakout.choose_own",
                settings.choose_own_room,
                |settings, on| settings.choose_own_room = on,
                cx,
            ))
            .child(toggle(
                "rooms-return",
                "calls.breakout.let_return",
                settings.return_to_main,
                |settings, on| settings.return_to_main = on,
                cx,
            ))
            .child(toggle(
                "rooms-move",
                "calls.breakout.move_people",
                settings.move_automatically,
                |settings, on| settings.move_automatically = on,
                cx,
            ))
            .child(toggle(
                "rooms-time-limit",
                "calls.breakout.time_limit",
                minutes > 0,
                |settings, on| settings.minutes = if on { 30 } else { 0 },
                cx,
            ))
            .when(minutes > 0, |page| {
                page.child(muted(tr("calls.breakout.time_limit_detail")))
                    .child(h_flex().child(limit))
            })
            .child(
                self.answers(
                    Button::new("rooms-settings-save")
                        .label(tr("common.save"))
                        .primary()
                        .small()
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.request(RoomsRequest::SaveSettings(saved.clone()), cx)
                        })),
                    cx,
                ),
            )
            .into_any_element()
    }

    /// Only the organizer chooses who else manages the rooms.
    fn managers_section(&self, settings: &RoomSettings, cx: &Context<Self>) -> Option<Div> {
        let managers = settings.managers();
        let choices = match &self.planned {
            Some(planned) => {
                let invited = planned.invited.clone().unwrap_or_default();
                invited.manager_choices(&managers)
            }
            None => {
                let call = self.app.read(cx).call.as_ref()?;
                if !call.model.organizes_meeting() {
                    return None;
                }
                call.model.manager_choices(&managers)
            }
        };
        let label = tr("calls.breakout.assign_managers");
        let section = v_flex().w_full().gap(px(8.)).child(
            h_flex()
                .w_full()
                .gap(px(12.))
                .items_center()
                .justify_between()
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_size(theme::text_label())
                        .child(label.clone()),
                )
                .child(
                    Switch::new("rooms-managers")
                        .checked(self.with_managers)
                        .accessibility_label(label)
                        .on_click(cx.listener(|this, checked: &bool, _, cx| {
                            this.with_managers = *checked;
                            if let (false, Page::Settings(settings)) = (*checked, &mut this.page) {
                                settings.clear_managers();
                            }
                            cx.notify();
                        })),
                ),
        );
        if !self.with_managers {
            return Some(section);
        }
        if choices.is_empty() {
            let reason = match &self.planned {
                None => "calls.breakout.no_presenters",
                Some(planned) if planned.invited_failed => "calls.breakout.people_failed",
                Some(_) => "calls.breakout.no_invited_presenters",
            };
            return Some(section.child(muted(tr(reason))));
        }
        let boxes = choices.into_iter().map(|(person, name)| {
            let name = name.unwrap_or_else(|| tr("calls.model.someone"));
            let manages = managers.iter().any(|manager| manager.mri == person.mri);
            let tag = format!("rooms-manager-{}", person.mri);
            div()
                .debug_selector({
                    let tag = tag.clone();
                    move || tag
                })
                .child(
                    Checkbox::new(SharedString::from(tag))
                        .label(name)
                        .checked(manages)
                        .on_click(cx.listener(move |this, checked: &bool, _, cx| {
                            if let Page::Settings(settings) = &mut this.page {
                                settings.set_manager(&person, *checked);
                            }
                            cx.notify();
                        })),
                )
        });
        Some(section.children(boxes))
    }

    /// Shown while somebody else controls the rooms, and to a manager before they take over.
    fn control_page(&self, controller: Option<String>, cx: &Context<Self>) -> AnyElement {
        page_body()
            .children(
                controller
                    .map(|name| heading(tr_with("calls.breakout.in_control", &[("name", &name)]))),
            )
            .child(muted(tr("calls.breakout.one_at_a_time")))
            .child(
                Button::new("rooms-manage")
                    .label(tr("calls.breakout.manage"))
                    .primary()
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.page = Page::Rooms;
                        this.app
                            .update(cx, |state, cx| state.control_breakout_rooms(cx));
                        cx.notify();
                    })),
            )
            .into_any_element()
    }

    /// Shown instead of the rooms once the meeting started.
    fn started_page(&self, cx: &Context<Self>) -> AnyElement {
        page_body()
            .child(muted(tr("calls.breakout.started")))
            .child(
                h_flex().child(
                    Button::new("rooms-join")
                        .label(tr("common.join"))
                        .icon(IconName::Video)
                        .primary()
                        .on_click(cx.listener(|this, _, window, cx| {
                            let Some(planned) = &this.planned else {
                                return;
                            };
                            let url = planned.event.join_url.clone();
                            let title = planned.event.subject.clone();
                            window.close_dialog(cx);
                            this.app.update(cx, |state, cx| {
                                state.join_calendar_meeting(url.as_deref(), &title, cx)
                            });
                        })),
                ),
            )
            .into_any_element()
    }

    fn rooms_page(&self, cx: &Context<Self>) -> Option<AnyElement> {
        let app = self.app.clone();
        let state = app.read(cx);
        let board = self.board(cx)?;
        let in_call = self.planned.is_none();
        let loaded = board.loaded.as_ref()?;
        let people = self.people(cx);
        let busy = board.running.is_some();
        let any_open = !board.open_rooms().is_empty();
        let targets: Vec<MeetingTarget> = board
            .rooms()
            .iter()
            .filter(|room| board.is_open(room) == any_open)
            .map(|room| room.target.clone())
            .collect();
        let assigned = |mri: &str| {
            let mut rooms = board.rooms().iter();
            rooms.any(|room| room.people.iter().any(|person| person.mri == mri))
        };
        let unassigned: Vec<AnyElement> = people
            .iter()
            .filter(|(person, _)| !assigned(&person.mri))
            .map(|(person, name)| self.person_row(state, person, name, None, cx))
            .collect();
        let everybody: Vec<RoomPerson> = people.iter().map(|(person, _)| person.clone()).collect();
        let shuffled = board.shuffled(everybody, |mri| {
            // Nobody is here yet, so nobody loses a room.
            let Some(call) = state.call.as_ref().filter(|_| in_call) else {
                return true;
            };
            let mut tiles = call.model.tiles.iter();
            call.model.own_mri.as_deref() == Some(mri)
                || tiles.any(|tile| tile.mri == mri && tile.state == TileState::Present)
        });
        let next_name = room_names(loaded.rooms.len() + 1..=loaded.rooms.len() + 1).remove(0);
        let full = loaded.rooms.len() >= MOST_ROOMS;
        let more = self.more_button(loaded.settings.clone(), any_open, busy, cx);
        let rooms: Vec<AnyElement> = loaded
            .rooms
            .iter()
            .map(|room| {
                let open = board.is_open(room);
                let inside: Vec<AnyElement> = room
                    .people
                    .iter()
                    .map(|person| {
                        let thread = room.target.thread_id.as_str();
                        let name = self.name_of(person, cx);
                        self.person_row(state, person, &name, Some(thread), cx)
                    })
                    .collect();
                v_flex()
                    .id(SharedString::from(room.target.thread_id.clone()))
                    .w_full()
                    .child(self.room_header(room, open, busy, cx))
                    .when(inside.is_empty(), |list| {
                        list.child(
                            muted(tr("calls.breakout.empty"))
                                .px(px(SIDE))
                                .pb(px(8.))
                                .text_size(theme::text_small()),
                        )
                    })
                    .children(inside)
                    .into_any_element()
            })
            .collect();
        let main = Button::new("rooms-open-close")
            .label(if any_open {
                tr("calls.breakout.close_all")
            } else {
                tr("calls.breakout.open_all")
            })
            .small()
            .disabled(busy)
            .on_click(cx.listener(move |this, _, _, cx| {
                let rooms = targets.clone();
                let request = if any_open {
                    RoomsRequest::Close(rooms)
                } else {
                    RoomsRequest::Open(rooms)
                };
                this.request(request, cx)
            }));
        let main = if any_open {
            main.danger()
        } else {
            main.primary()
        };
        let actions = h_flex()
            .w_full()
            .px(px(SIDE))
            .py(px(8.))
            .gap(px(6.))
            .items_center()
            .children(in_call.then_some(main))
            .child(div().flex_1())
            .child(
                Button::new("rooms-add")
                    .icon(IconName::Plus)
                    .ghost()
                    .small()
                    .tooltip(tr("calls.breakout.add"))
                    .disabled(busy || full)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        let name = next_name.clone();
                        this.request(RoomsRequest::Add { name }, cx)
                    })),
            )
            .child(more);
        let list = v_flex()
            .w_full()
            .pb(px(12.))
            .when(!unassigned.is_empty(), |list| {
                list.child(
                    h_flex()
                        .w_full()
                        .h(px(ROW_HEIGHT))
                        .flex_none()
                        .px(px(SIDE))
                        .items_center()
                        .justify_between()
                        .child(heading(format!(
                            "{} ({})",
                            tr("calls.breakout.unassigned"),
                            unassigned.len()
                        )))
                        .child(
                            Button::new("rooms-shuffle")
                                .label(tr("calls.breakout.shuffle"))
                                .ghost()
                                .xsmall()
                                .disabled(busy)
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.request(RoomsRequest::Change(shuffled.clone()), cx)
                                })),
                        ),
                )
                .children(unassigned)
            })
            .children(rooms);
        let scrolled = div()
            .id("call-breakout-list")
            .flex_1()
            .min_h_0()
            .overflow_y_scrollbar()
            .track_scroll(&self.scroll)
            .child(with_stops_in_view(
                "call-breakout-stops",
                &self.scroll,
                list,
            ));
        Some(
            v_flex()
                .size_full()
                .min_h_0()
                .child(actions)
                .child(with_top_edge(scrolled, &self.scroll, SCROLL_DIVIDER))
                .into_any_element(),
        )
    }

    fn more_button(
        &self,
        settings: RoomSettings,
        any_open: bool,
        busy: bool,
        cx: &Context<Self>,
    ) -> impl IntoElement + use<> {
        let panel = cx.entity();
        let in_call = self.planned.is_none();
        Button::new("rooms-menu")
            .disabled(busy)
            .icon(IconName::Ellipsis)
            .ghost()
            .small()
            .accessibility_label(more_for(&tr("calls.breakout.title")))
            .tooltip(tr("calls.organizer.more"))
            .dropdown_menu_with_anchor(Anchor::TopRight, move |popup, _, _| {
                let item = |label: &str, icon, page: Page| {
                    let panel = panel.clone();
                    PopupMenuItem::new(tr(label))
                        .icon(icon)
                        .on_click(move |_, window, cx| {
                            panel.update(cx, |this, cx| this.show(page.clone(), window, cx))
                        })
                };
                let announce = item(
                    "calls.breakout.announce",
                    IconName::Megaphone,
                    Page::Announce,
                );
                popup
                    .min_w(px(MENU_WIDTH))
                    .when(in_call, |popup| popup.item(announce.disabled(!any_open)))
                    .item(item(
                        "calls.breakout.settings",
                        IconName::Settings,
                        Page::Settings(settings.clone()),
                    ))
                    .separator()
                    .item(item(
                        "calls.breakout.remove_all",
                        IconName::Trash,
                        Page::DeleteAll,
                    ))
            })
    }

    fn room_header(
        &self,
        room: &BreakoutRoom,
        open: bool,
        busy: bool,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        let panel = cx.entity();
        let menu_room = room.clone();
        let in_call = self.planned.is_none();
        // Before the meeting every room is closed, and only the number of people says something.
        let status = match (in_call, open) {
            (false, _) => room.people.len().to_string(),
            (true, true) => tr("calls.breakout.is_open"),
            (true, false) => tr("calls.breakout.is_closed"),
        };
        let spoken = match in_call {
            true => status.clone(),
            false => counted(&tr("calls.meeting.people"), room.people.len()),
        };
        h_flex()
            .id("header")
            .group_named(joined([room.name.clone(), spoken]))
            .w_full()
            .h(px(ROW_HEIGHT))
            .flex_none()
            .px(px(SIDE))
            .gap(px(8.))
            .items_center()
            .child(icon(IconName::DoorOpen, 15., theme::text_muted()))
            .child(
                div()
                    .text_size(theme::text_label())
                    .font_weight(FontWeight::SEMIBOLD)
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .child(room.name.clone()),
            )
            .child(
                div()
                    .flex_none()
                    .text_size(theme::text_small())
                    .text_color(if open {
                        theme::green()
                    } else {
                        theme::text_muted()
                    })
                    .child(status),
            )
            .child(
                Button::new(SharedString::from(format!(
                    "room-menu-{}",
                    room.target.thread_id
                )))
                .icon(IconName::Ellipsis)
                .ghost()
                .xsmall()
                .disabled(busy)
                .accessibility_label(more_for(&room.name))
                .tooltip(tr("calls.organizer.more"))
                .dropdown_menu_with_anchor(Anchor::TopRight, move |popup, _, _| {
                    room_menu(popup, &panel, &menu_room, open, in_call)
                }),
            )
    }

    fn person_row(
        &self,
        state: &AppState,
        person: &RoomPerson,
        name: &str,
        inside: Option<&str>,
        cx: &Context<Self>,
    ) -> AnyElement {
        let user_id = person.mri.strip_prefix("8:orgid:");
        let panel = cx.entity();
        let (menu_person, inside) = (person.clone(), inside.map(str::to_owned));
        h_flex()
            .id(SharedString::from(format!("person-{}", person.mri)))
            .group_named(name.to_owned())
            .w_full()
            .h(px(ROW_HEIGHT))
            .flex_none()
            .px(px(SIDE))
            .gap(px(8.))
            .items_center()
            .child(person_avatar(&state.directory, user_id, name, AVATAR_SIZE))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_size(theme::text_label())
                    .child(name.to_owned()),
            )
            .child(
                Button::new(SharedString::from(format!("room-person-{}", person.mri)))
                    .icon(IconName::ArrowRight)
                    .ghost()
                    .xsmall()
                    .accessibility_label(joined([
                        name.to_owned(),
                        tr("calls.breakout.choose_room"),
                    ]))
                    .tooltip(tr("calls.breakout.choose_room"))
                    .dropdown_menu_with_anchor(Anchor::TopRight, move |popup, _, cx| {
                        person_menu(popup, &panel, &menu_person, inside.as_deref(), cx)
                    }),
            )
            .into_any_element()
    }
}

fn room_menu(
    popup: PopupMenu,
    panel: &Entity<BreakoutPanel>,
    room: &BreakoutRoom,
    open: bool,
    in_call: bool,
) -> PopupMenu {
    let (switch, rename, delete) = (panel.clone(), panel.clone(), panel.clone());
    let target = room.target.clone();
    let (renamed, deleted) = (room.clone(), room.clone());
    let switch_item = PopupMenuItem::new(if open {
        tr("calls.breakout.close")
    } else {
        tr("calls.breakout.open")
    })
    .icon(IconName::DoorOpen)
    .on_click(move |_, _, cx| {
        let rooms = vec![target.clone()];
        let request = if open {
            RoomsRequest::Close(rooms)
        } else {
            RoomsRequest::Open(rooms)
        };
        switch.update(cx, |this, cx| this.request(request, cx))
    });
    popup
        .min_w(px(MENU_WIDTH))
        .when(in_call, |popup| popup.item(switch_item))
        .item(
            PopupMenuItem::new(tr("calls.breakout.rename"))
                .icon(IconName::Pencil)
                .on_click(move |_, window, cx| {
                    let page = Page::Rename(renamed.clone());
                    rename.update(cx, |this, cx| this.show(page, window, cx))
                }),
        )
        .item(
            PopupMenuItem::new(tr("calls.breakout.delete"))
                .icon(IconName::Trash)
                .on_click(move |_, window, cx| {
                    let page = Page::Delete(deleted.clone());
                    delete.update(cx, |this, cx| this.show(page, window, cx))
                }),
        )
}

fn person_menu(
    mut popup: PopupMenu,
    panel: &Entity<BreakoutPanel>,
    person: &RoomPerson,
    inside: Option<&str>,
    cx: &App,
) -> PopupMenu {
    let Some(board) = panel.read(cx).board(cx) else {
        return popup;
    };
    let busy = board.running.is_some();
    let rooms = board.rooms().iter();
    let rooms = rooms.map(|room| (room.name.clone(), Some(room.target.thread_id.clone())));
    for (name, thread) in rooms.chain([(tr("calls.breakout.unassigned"), None)]) {
        let panel = panel.clone();
        let change = board.moved(person, thread.as_deref());
        popup = popup.item(
            PopupMenuItem::new(name)
                .checked(thread.as_deref() == inside)
                .disabled(busy)
                .on_click(move |_, _, cx| {
                    if !change.is_empty() {
                        let request = RoomsRequest::Change(change.clone());
                        panel.update(cx, |this, cx| this.request(request, cx));
                    }
                }),
        );
    }
    popup
}

impl Render for BreakoutPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let state = self.app.read(cx);
        let in_call = self.planned.is_none();
        let model = state.call.as_ref().filter(|_| in_call);
        let model = model.map(|call| &call.model);
        let people = self.people(cx).len();
        let board = self.board(cx);
        let waits_for_people = (self.planned.as_ref())
            .is_some_and(|planned| planned.invited.is_none() && !planned.invited_failed);
        let no_people = (self.planned.as_ref()).is_some_and(|planned| planned.invited_failed);
        let started = self.has_started(cx);
        let (loaded, empty, failed, creating) =
            board.map_or((false, true, false, false), |board| {
                let creating = matches!(board.running, Some(RoomsRequest::Create { .. }));
                (
                    board.loaded.is_some() && !waits_for_people,
                    board.rooms().is_empty(),
                    board.failed,
                    creating,
                )
            });
        let waiting = model.filter(|model| !model.controls_rooms()).map(|model| {
            let controller = model.breakout_board.controller.as_ref();
            controller.map(|mri| {
                let tile = model.tiles.iter().find(|tile| tile.mri == *mri);
                tile.map_or_else(|| tr("calls.model.someone"), |tile| tile.name.clone())
            })
        });
        let content = match self.page.clone() {
            _ if waiting.is_some() => self.control_page(waiting.flatten(), cx),
            _ if started => self.started_page(cx),
            _ if creating => page_body()
                .child(muted(tr("calls.breakout.creating")))
                .into_any_element(),
            Page::Settings(settings) => div()
                .id("call-breakout-settings")
                .flex_1()
                .min_h_0()
                .overflow_y_scrollbar()
                .track_scroll(&self.settings_scroll)
                .child(with_stops_in_view(
                    "call-breakout-settings-stops",
                    &self.settings_scroll,
                    self.settings_page(&settings, cx),
                ))
                .into_any_element(),
            Page::Rename(_) => self.text_page(tr("calls.breakout.rename"), tr("common.save"), cx),
            Page::Announce => self.text_page(tr("calls.breakout.announce"), tr("common.send"), cx),
            Page::Delete(room) => self.delete_page(
                tr_with("calls.breakout.delete_question", &[("name", &room.name)]),
                None,
                RoomsRequest::Delete(room.target),
                cx,
            ),
            Page::DeleteAll => self.delete_page(
                tr("calls.breakout.remove_question"),
                Some(tr("calls.breakout.remove_detail")),
                RoomsRequest::DeleteAll,
                cx,
            ),
            Page::Rooms if !loaded => page_body()
                .when(!failed, |page| {
                    page.child(muted(tr("calls.breakout.loading")))
                })
                .into_any_element(),
            Page::Rooms if empty => self.create_page(people, cx),
            Page::Rooms => self
                .rooms_page(cx)
                .unwrap_or_else(|| Empty.into_any_element()),
        };
        let error = (failed || no_people).then(|| {
            h_flex()
                .w_full()
                .flex_none()
                .px(px(SIDE))
                .py(px(8.))
                .gap(px(8.))
                .items_center()
                .child(
                    read_text(
                        "rooms-error",
                        if !failed {
                            tr("calls.breakout.people_failed")
                        } else if loaded {
                            tr("calls.breakout.action_failed")
                        } else {
                            tr("calls.breakout.load_failed")
                        },
                    )
                    .flex_1()
                    .min_w_0()
                    .text_size(theme::text_small())
                    .text_color(theme::red()),
                )
                .child(
                    Button::new("rooms-retry")
                        .label(tr("common.retry"))
                        .ghost()
                        .xsmall()
                        .on_click(
                            cx.listener(|this, _, _, cx| this.request(RoomsRequest::Load, cx)),
                        ),
                )
        });
        let body = v_flex()
            .size_full()
            .min_h_0()
            .children(error)
            .child(content);
        if let Some(planned) = &self.planned {
            let room = f32::from(window.viewport_size().height) - DIALOG_CHROME;
            return div()
                .track_focus(&planned.focus)
                .h(px(DIALOG_HEIGHT.min(room)))
                .mx(px(-SIDE))
                .child(body)
                .debug_selector(|| "planned-rooms".into())
                .into_any_element();
        }
        let app = self.app.clone();
        side_panel(
            "call-breakout-panel",
            tr("calls.breakout.title"),
            tr("common.close"),
            move |cx| app.update(cx, |state, cx| state.close_breakout_rooms(cx)),
            body,
        )
        .debug_selector(|| "shell/islands/main/call-breakout".into())
        .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use calling::MeetingTarget;
    use gpui_kit::{
        AppContext as _, Context, IntoElement, Render, Task, TestAppContext, Window, div,
    };
    use store::Store;

    use super::{
        BreakoutBoard, BreakoutPanel, CalendarEvent, PlannedRooms, RoomsRequest, automatic_label,
        limit_label, people_per_room, room_names,
    };
    use crate::app_state::{AppState, Mode};

    #[gpui_kit::test]
    fn the_rooms_are_read_again_when_the_meeting_ends_during_a_request(cx: &mut TestAppContext) {
        struct Page;
        impl Render for Page {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                div()
            }
        }
        cx.update(gpui_kit::init);
        let store = Arc::new(Store::open_in_memory().unwrap());
        let mode = Mode {
            demo: true,
            ..Default::default()
        };
        let app = cx.new(|_| AppState::new(store, mode));
        let (_, cx) = cx.add_window_view(|_, _| Page);
        let panel = cx.update(|window, cx| {
            cx.new(|cx| {
                let mut panel = BreakoutPanel::new(app, window, cx);
                panel.planned = Some(PlannedRooms {
                    event: CalendarEvent::default(),
                    target: MeetingTarget {
                        thread_id: "19:meeting_x@thread.v2".into(),
                        message_id: None,
                        tenant_id: String::new(),
                        organizer_id: String::new(),
                        meeting_data: None,
                    },
                    board: BreakoutBoard::default(),
                    invited: None,
                    invited_failed: false,
                    invited_loading: false,
                    ran: true,
                    focus: cx.focus_handle(),
                    _watch: Task::ready(()),
                    _focus_lost: cx.on_focus_lost(window, |_, _, _| {}),
                });
                panel.request(RoomsRequest::Load, cx);
                panel.follow_meeting(cx);
                panel
            })
        });
        panel.read_with(cx, |panel, _| {
            assert!(panel.planned.as_ref().unwrap().board.outdated);
        });
        cx.run_until_parked();
        panel.read_with(cx, |panel, _| {
            let board = &panel.planned.as_ref().unwrap().board;
            assert!(board.loaded.is_some() && !board.outdated && board.running.is_none());
        });
    }

    #[test]
    fn the_automatic_choice_says_how_many_people_a_room_gets() {
        let _guard = crate::i18n::locale_test_lock();
        assert_eq!(people_per_room(5, 2), (2, 3));
        assert_eq!(people_per_room(4, 2), (2, 2));
        assert_eq!(people_per_room(0, 0), (0, 0));
        let label = automatic_label(5, 2);
        assert!(label.contains('2') && label.contains('3'), "{label}");
        assert!(automatic_label(2, 2).contains("1 person"));
        assert_eq!(room_names(2..=3), ["Room 2", "Room 3"]);
        assert_eq!(limit_label(90), "1:30");
    }
}
