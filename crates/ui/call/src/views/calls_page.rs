use std::time::Duration;

use chrono::{Local, Offset, Utc};
use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::component::menu::{ContextMenuExt as _, PopupMenuItem};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::{Disableable as _, Selectable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use app_ui_kit::list_cursor::{ListCursor, ListKey, RowSpot, TabStop as _};
use app_ui_kit::spoken::{SpokenControl as _, joined, read_heading, read_text};

use super::avatar::person_avatar;
use super::call_people::search_box;
use super::new_chat::{INPUT_MIN_WIDTH, NarrowField, NewChatDraft};
use super::profile_card::audio_call_tooltip;
use super::scroll_edge::{scroll_offset, with_top_edge};
use super::widgets::{icon, menu_icon, symbol};
use crate::active_locale::localized_input;
use crate::app_state::{AppEvent, AppState};
use crate::call::{
    CALL_ROW_HEIGHT, CallRow, EMPTY_HEIGHT, HistoryFilter, ListEntry, SpeedDialEntry,
};
use crate::i18n::tr;
use crate::theme::{self, ElevatedSurface as _};

pub const CALLS_DIAL_TAG: &str = "shell/islands/main/calls-dial";
pub const CALLS_HISTORY_TAG: &str = "shell/islands/main/calls-history";
pub const CALLS_SPEED_DIAL_TAG: &str = "shell/islands/main/calls-speed-dial";
pub const CALLS_DETAILS_TAG: &str = "shell/islands/main/calls-details";
pub const CALLS_DIAL_TO_TAG: &str = "shell/islands/main/calls-dial/to";
pub const CALLS_HISTORY_TITLE_TAG: &str = "shell/islands/main/calls-history/title";
pub const CALLS_HISTORY_SEARCH_TAG: &str = "shell/islands/main/calls-history/search";
const HISTORY_SEARCH_WIDTH: f32 = 220.;
pub const CALLS_HISTORY_FILTERS_TAG: &str = "shell/islands/main/calls-history/filters";
const CALL_BACK_TAG: &str = "calls-row-call-back";
pub const HISTORY_CURSOR_TAG: &str = "shell/islands/main/calls-history/cursor";
pub const SPEED_DIAL_CURSOR_TAG: &str = "shell/islands/main/calls-speed-dial/cursor";
const DETAILS_BACK_TAG: &str = "calls-details-back";
const CALLS_SCROLL_DIVIDER: &str = "shell/islands/main/calls-history/divider-scroll";
const SPEED_DIAL_WIDTH: f32 = 340.;
const SPEED_DIAL_MIN_WINDOW_WIDTH: f32 = 1100.;
const CALLS_SPEED_DIAL_TOGGLE_TAG: &str = "calls-speed-dial-toggle";
const HEADER_HEIGHT: f32 = 60.;
pub const PAGE_PADDING: f32 = 20.;
const DIAL_WIDTH: f32 = 340.;
/// The dial column in a window where History, beside a full dial, has no room for its
/// title and filters on one line.
const DIAL_NARROW_WIDTH: f32 = 240.;
const DIAL_NARROW_BELOW_WINDOW_WIDTH: f32 = 800.;
/// The people field of the narrow dial. Its empty input stays beside "To:". Beside a
/// picked person the input may be narrower by what the dial is narrower, so a name that
/// shares a line with the input in the full dial also does in the narrow one.
const DIAL_NARROW_FIELD: NarrowField = NarrowField {
    below_window_width: DIAL_NARROW_BELOW_WINDOW_WIDTH,
    empty_input_min_width: 96.,
    input_min_width: INPUT_MIN_WIDTH - (DIAL_WIDTH - DIAL_NARROW_WIDTH),
};
const HISTORY_HEADER_HEIGHT: f32 = 52.;
const HISTORY_FILTER_HEIGHT: f32 = 24.;
const CALL_BUTTON_HEIGHT: f32 = 32.;
const FALLBACK_VIEWPORT: f32 = 900.;
const VIEWPORT_MARGIN: f32 = 300.;
const AVATAR_SIZE: f32 = 36.;
const DETAILS_AVATAR_SIZE: f32 = 64.;
const ROW_CALL_SIZE: f32 = 28.;
const LIST_PADDING: f32 = 8.;
const REFRESH_INTERVAL: Duration = Duration::from_secs(30);

fn meeting_avatar(size: f32) -> Div {
    div()
        .size(px(size))
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .rounded_full()
        .bg(theme::border_strong())
        .child(icon(IconName::Video, size * 0.44, theme::text()))
}

fn row_avatar(directory: &crate::data::Directory, row: &CallRow, size: f32) -> AnyElement {
    if row.meeting {
        meeting_avatar(size).into_any_element()
    } else {
        person_avatar(directory, row.user_id.as_deref(), &row.title, size)
    }
}

fn row_words(row: &CallRow) -> String {
    joined([
        row.title.clone(),
        row.subline.clone(),
        row.time_label.clone(),
    ])
}

fn call_row(
    state: &Entity<AppState>,
    row: &CallRow,
    can_open_chat: bool,
    on_speed_dial: bool,
    selected: bool,
    has_keys: bool,
    directory: &crate::data::Directory,
    show_details: impl Fn(&mut Window, &mut App) + 'static,
) -> AnyElement {
    let avatar = row_avatar(directory, row, AVATAR_SIZE);
    let title_color = if row.missed {
        theme::red_soft()
    } else {
        theme::text()
    };
    let group = SharedString::from(format!("call-{}", row.key));
    let button_state = state.clone();
    let button_row = row.clone();
    let menu_state = state.clone();
    let menu_row = row.clone();
    let can_call_back = !row.meeting && row.user_id.is_some();
    let can_add_to_speed_dial = can_call_back && !on_speed_dial;
    h_flex()
        .id(group.clone())
        .button_named(row_words(row))
        .when(has_keys, |row| row.aria_active_descendant())
        .debug_selector({
            let group = group.clone();
            move || group.to_string()
        })
        .group(group.clone())
        .h(px(CALL_ROW_HEIGHT))
        .flex_none()
        .px(px(10.))
        .gap(px(12.))
        .items_center()
        .rounded(px(8.))
        .cursor_pointer()
        .when(selected, |row| {
            row.bg(theme::surface_raised()).contrast_outline()
        })
        .hover(|row| row.bg(theme::row_hover()))
        .child(avatar)
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .gap(px(2.))
                .child(
                    h_flex()
                        .gap(px(8.))
                        .items_baseline()
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_size(theme::text_body())
                                .text_color(title_color)
                                .child(row.title.clone()),
                        )
                        .child(
                            div()
                                .flex_none()
                                .text_size(theme::text_caption())
                                .text_color(theme::text_muted())
                                .child(row.time_label.clone()),
                        ),
                )
                .child(
                    div()
                        .truncate()
                        .text_size(theme::text_small())
                        .text_color(if row.missed {
                            theme::red_soft()
                        } else {
                            theme::text_muted()
                        })
                        .child(row.subline.clone()),
                ),
        )
        .when(!can_call_back, |row| {
            row.child(div().w(px(ROW_CALL_SIZE)).flex_none())
        })
        .when(can_call_back, |row| {
            row.child(
                div()
                    .id("call-back")
                    .debug_selector(|| CALL_BACK_TAG.into())
                    .size(px(ROW_CALL_SIZE))
                    .flex()
                    .flex_none()
                    .items_center()
                    .justify_center()
                    .rounded(px(6.))
                    .invisible()
                    .group_hover(group, |button| button.visible())
                    .hover(|button| button.bg(theme::border_strong()))
                    // Shows only under the mouse, and a screen reader's press would reach the row
                    // under it. The details have the same button.
                    .tooltip(|window, cx| {
                        gpui_kit::component::tooltip::Tooltip::new(tr("calls.page.call_back"))
                            .build(window, cx)
                    })
                    .child(icon(IconName::Phone, 16., theme::text_soft()))
                    .on_click(move |_, _, cx| {
                        cx.stop_propagation();
                        button_state.update(cx, |state, cx| {
                            state.call_back_from_history(&button_row, cx)
                        });
                    }),
            )
        })
        .on_press(move |_, window, cx| show_details(window, cx))
        .context_menu(move |popup, _, _| {
            let call_state = menu_state.clone();
            let call_row = menu_row.clone();
            let chat_state = menu_state.clone();
            let chat_row = menu_row.clone();
            let dial_state = menu_state.clone();
            let dial_row = menu_row.clone();
            let delete_state = menu_state.clone();
            let delete_row = menu_row.clone();
            popup
                .when(can_call_back, |popup| {
                    popup.item(
                        PopupMenuItem::new(tr("calls.page.call_back"))
                            .icon(menu_icon(IconName::Phone))
                            .on_click(move |_, _, cx| {
                                call_state.update(cx, |state, cx| {
                                    state.call_back_from_history(&call_row, cx)
                                });
                            }),
                    )
                })
                .when(can_open_chat, |popup| {
                    popup.item(
                        PopupMenuItem::new(tr("calls.page.open_chat"))
                            .icon(menu_icon(IconName::MessageSquare))
                            .on_click(move |_, _, cx| {
                                chat_state.update(cx, |state, cx| {
                                    state.open_chat_of_call_row(&chat_row, cx)
                                });
                            }),
                    )
                })
                .when(can_add_to_speed_dial, |popup| {
                    popup.item(
                        PopupMenuItem::new(tr("calls.page.speed_dial_add"))
                            .icon(menu_icon(IconName::Star))
                            .on_click(move |_, _, cx| {
                                let Some(user_id) = dial_row.user_id.as_deref() else {
                                    return;
                                };
                                dial_state.update(cx, |state, cx| {
                                    state.add_to_speed_dial(user_id, &dial_row.title, cx)
                                });
                            }),
                    )
                })
                .item(
                    PopupMenuItem::new(tr("common.delete"))
                        .icon(menu_icon(IconName::Delete))
                        .on_click(move |_, _, cx| {
                            delete_state.update(cx, |state, cx| {
                                state.delete_call_from_history(&delete_row, cx)
                            });
                        }),
                )
        })
        .into_any_element()
}

fn history_filters(page: &WeakEntity<CallsPage>, current: HistoryFilter) -> AnyElement {
    let filters = HistoryFilter::ALL.into_iter().enumerate();
    let pills = filters.map(|(index, filter)| {
        let selected = filter == current;
        let page = page.clone();
        div()
            .id(SharedString::from(format!(
                "calls-filter-{}",
                filter.label()
            )))
            .button_named(filter.label())
            .aria_toggled(selected.into())
            .debug_selector(move || history_filter_selector(index))
            .h(px(HISTORY_FILTER_HEIGHT))
            .px(px(8.))
            .tab_stop_with_ring()
            .flex()
            .flex_none()
            .items_center()
            .rounded_full()
            .cursor_pointer()
            .text_size(theme::text_small())
            .when(selected, |pill| {
                pill.bg(theme::accent()).text_color(theme::on_accent())
            })
            .when(!selected, |pill| {
                pill.bg(theme::surface_raised())
                    .text_color(theme::text_soft())
                    .hover(|pill| pill.bg(theme::border_strong()))
            })
            .child(filter.label())
            .on_press(move |_, _, cx| {
                page.update(cx, |page, cx| page.set_filter(filter, cx)).ok();
            })
    });
    // Filters that together are wider than History wrap onto a second line.
    h_flex()
        .debug_selector(|| CALLS_HISTORY_FILTERS_TAG.into())
        .flex_wrap()
        .gap(px(6.))
        .items_center()
        .children(pills)
        .into_any_element()
}

fn history_search(search: &Entity<InputState>) -> Div {
    search_box(search, HISTORY_FILTER_HEIGHT)
        .debug_selector(|| CALLS_HISTORY_SEARCH_TAG.into())
        .w(px(HISTORY_SEARCH_WIDTH))
        .max_w_full()
}

fn empty_row(text: &'static str) -> AnyElement {
    read_text("calls-history-empty", text)
        .h(px(EMPTY_HEIGHT))
        .flex()
        .items_center()
        .justify_center()
        .text_size(theme::text_label())
        .text_color(theme::text_muted())
        .into_any_element()
}

/// The menu of a row gives the keyboard back to the list, which then goes on from that row.
fn after_right_click(
    row: AnyElement,
    go_to: impl Fn(&MouseDownEvent, &mut Window, &mut App) + 'static,
) -> AnyElement {
    div()
        .flex_none()
        .capture_any_mouse_down(move |event, window, cx| {
            if event.button == MouseButton::Right {
                go_to(event, window, cx);
            }
        })
        .child(row)
        .into_any_element()
}

fn expired_row() -> AnyElement {
    div()
        .h(px(EMPTY_HEIGHT))
        .flex()
        .items_center()
        .px(px(10.))
        .text_size(theme::text_small())
        .text_color(theme::text_muted())
        .child(
            read_text("calls-history-expired", tr("calls.page.expired"))
                .w_full()
                .text_center(),
        )
        .into_any_element()
}

fn speed_dial_row(
    state: &Entity<AppState>,
    entry: &SpeedDialEntry,
    has_keys: bool,
    directory: &crate::data::Directory,
) -> AnyElement {
    let click_state = state.clone();
    let user_id = entry.user_id.clone();
    let menu_state = state.clone();
    let menu_user_id = entry.user_id.clone();
    h_flex()
        .id(SharedString::from(format!("speed-dial-{}", entry.user_id)))
        .button_named(audio_call_tooltip(&entry.name))
        .when(has_keys, |row| row.aria_active_descendant())
        .h(px(CALL_ROW_HEIGHT))
        .flex_none()
        .px(px(10.))
        .gap(px(12.))
        .items_center()
        .rounded(px(8.))
        .cursor_pointer()
        .hover(|row| row.bg(theme::row_hover()))
        .child(person_avatar(
            directory,
            Some(&entry.user_id),
            &entry.name,
            AVATAR_SIZE,
        ))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .text_size(theme::text_body())
                .text_color(theme::text())
                .child(entry.name.clone()),
        )
        .on_press(move |_, _, cx| {
            click_state.update(cx, |state, cx| state.call_person(&user_id, false, cx));
        })
        .context_menu(move |popup, _, _| {
            let video_state = menu_state.clone();
            let video_user_id = menu_user_id.clone();
            let remove_state = menu_state.clone();
            let remove_user_id = menu_user_id.clone();
            popup
                .item(
                    PopupMenuItem::new(tr("calls.chrome.video_call"))
                        .icon(menu_icon(IconName::Video))
                        .on_click(move |_, _, cx| {
                            video_state.update(cx, |state, cx| {
                                state.call_person(&video_user_id, true, cx)
                            });
                        }),
                )
                .item(
                    PopupMenuItem::new(tr("calls.page.remove_speed_dial"))
                        .icon(menu_icon(IconName::Delete))
                        .on_click(move |_, _, cx| {
                            remove_state.update(cx, |state, cx| {
                                state.remove_from_speed_dial(&remove_user_id, cx)
                            });
                        }),
                )
        })
        .into_any_element()
}

pub fn shows_speed_dial(window_width: f32) -> bool {
    window_width >= SPEED_DIAL_MIN_WINDOW_WIDTH
}

/// Debug selector of one of History's filters, counted from the left.
pub fn history_filter_selector(index: usize) -> String {
    format!("{CALLS_HISTORY_FILTERS_TAG}/{index}")
}

/// Width of the dial column in a window of the given width.
fn dial_width(window_width: f32) -> f32 {
    if window_width < DIAL_NARROW_BELOW_WINDOW_WIDTH {
        DIAL_NARROW_WIDTH
    } else {
        DIAL_WIDTH
    }
}

pub struct CallsPage {
    app: Entity<AppState>,
    people: Entity<NewChatDraft>,
    speed_dial_people: Entity<NewChatDraft>,
    adding_speed_dial: bool,
    /// In a narrow window speed dial takes the place of the dial column.
    speed_dial_open: bool,
    details: Option<CallRow>,
    shown: bool,
    scroll: ScrollHandle,
    speed_dial_scroll: ScrollHandle,
    history_cursor: ListCursor,
    speed_dial_cursor: ListCursor,
    /// Around everything that the details take the place of.
    speed_dial_focus: FocusHandle,
    search: Entity<InputState>,
    _observations: [Subscription; 4],
}

fn calls_event(event: &AppEvent) -> bool {
    matches!(
        event,
        AppEvent::CallHistory
            | AppEvent::Call
            | AppEvent::Directory
            | AppEvent::Sidebar
            | AppEvent::Status
            | AppEvent::Selection
            | AppEvent::Ring
            | AppEvent::Refresh
    )
}

impl CallsPage {
    pub fn new(app: Entity<AppState>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let people_app = app.clone();
        let people = cx.new(|cx| {
            NewChatDraft::new(people_app, window, cx)
                .compact()
                .narrow(DIAL_NARROW_FIELD)
        });
        let speed_dial_app = app.clone();
        let speed_dial_people =
            cx.new(|cx| NewChatDraft::new(speed_dial_app, window, cx).compact());
        let search = localized_input(|| tr("calls.page.filter_history"), window, cx);
        // The list outlives the window, the text in the box does not.
        app.update(cx, |state, cx| state.set_call_history_query("", cx));
        let observations = [
            cx.subscribe(&search, |this, search, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    let query = search.read(cx).value();
                    this.scroll.set_offset(Point::default());
                    this.history_cursor.reset();
                    (this.app).update(cx, |state, cx| state.set_call_history_query(&query, cx));
                }
            }),
            cx.subscribe(&app, |this, app, event: &AppEvent, cx| {
                if matches!(event, AppEvent::CallHistory) {
                    let state = app.read(cx);
                    let deleted = |row: &CallRow| state.call_is_deleted(row);
                    if this.details.as_ref().is_some_and(deleted) {
                        this.details = None;
                    }
                }
                if calls_event(event) {
                    cx.notify();
                }
            }),
            cx.observe(&people, |_, _, cx| cx.notify()),
            cx.observe(&speed_dial_people, |_, _, cx| cx.notify()),
        ];
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(REFRESH_INTERVAL).await;
                let alive = this
                    .update(cx, |page, cx| {
                        if page.shown {
                            cx.notify();
                        }
                    })
                    .is_ok();
                if !alive {
                    break;
                }
            }
        })
        .detach();
        CallsPage {
            app,
            people,
            speed_dial_people,
            adding_speed_dial: false,
            speed_dial_open: false,
            details: None,
            shown: false,
            scroll: ScrollHandle::new(),
            speed_dial_scroll: ScrollHandle::new(),
            history_cursor: ListCursor::new(HISTORY_CURSOR_TAG, cx),
            speed_dial_cursor: ListCursor::new(SPEED_DIAL_CURSOR_TAG, cx),
            speed_dial_focus: cx.focus_handle(),
            search,
            _observations: observations,
        }
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn set_dial_people(&mut self, people: Vec<super::new_chat::Pick>, cx: &mut App) {
        self.people
            .update(cx, |draft, cx| draft.set_chips(people, cx));
    }

    pub fn set_shown(&mut self, shown: bool, cx: &mut Context<Self>) {
        if self.shown == shown {
            return;
        }
        self.shown = shown;
        if shown {
            self.history_cursor.reset();
            self.speed_dial_cursor.reset();
            cx.notify();
        }
    }

    fn set_filter(&mut self, filter: HistoryFilter, cx: &mut Context<Self>) {
        self.history_cursor.reset();
        self.app
            .update(cx, |state, cx| state.set_call_history_filter(filter, cx));
    }

    fn call_picked(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let picked = self.people.read(cx).chips().to_vec();
        let [person] = picked.as_slice() else {
            return;
        };
        let user_id = person.user_id.clone();
        self.app
            .update(cx, |state, cx| state.call_person(&user_id, false, cx));
        self.people
            .update(cx, |people, cx| people.reset(window, cx));
    }

    fn open_speed_dial_add(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.adding_speed_dial = true;
        self.speed_dial_people
            .update(cx, |people, cx| people.focus_query(window, cx));
        cx.notify();
    }

    fn close_speed_dial_add(
        &mut self,
        event: &ClickEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.adding_speed_dial = false;
        if event.is_keyboard() {
            self.speed_dial_cursor.focus(window, cx);
        }
        self.speed_dial_people
            .update(cx, |people, cx| people.reset(window, cx));
        cx.notify();
    }

    fn confirm_speed_dial_add(
        &mut self,
        event: &ClickEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let picked = self.speed_dial_people.read(cx).chips().to_vec();
        self.app.update(cx, |state, cx| {
            for person in &picked {
                state.add_to_speed_dial(&person.user_id, &person.name, cx);
            }
        });
        self.close_speed_dial_add(event, window, cx);
    }

    fn speed_dial_adder(&self, cx: &mut Context<Self>) -> Div {
        let picked = !self.speed_dial_people.read(cx).chips().is_empty();
        v_flex()
            .gap(px(12.))
            .child(self.speed_dial_people.clone())
            .child(
                h_flex()
                    .gap(px(8.))
                    .justify_end()
                    .child(
                        Button::new("speed-dial-cancel")
                            .label(tr("common.cancel"))
                            .on_click(cx.listener(|this, event, window, cx| {
                                this.close_speed_dial_add(event, window, cx)
                            })),
                    )
                    .child(
                        Button::new("speed-dial-confirm")
                            .label(tr("common.add"))
                            .when(picked, |button| button.primary())
                            .disabled(!picked)
                            .on_click(cx.listener(|this, event, window, cx| {
                                this.confirm_speed_dial_add(event, window, cx)
                            })),
                    ),
            )
    }

    fn speed_dial_empty(&self, cx: &mut Context<Self>) -> Div {
        v_flex()
            .flex_1()
            .items_center()
            .justify_center()
            .gap(px(12.))
            .child(
                read_text("speed-dial-empty", tr("calls.page.speed_dial_empty"))
                    .px(px(20.))
                    .text_center()
                    .text_size(theme::text_label())
                    .text_color(theme::text_muted()),
            )
            .child(
                Button::new("speed-dial-empty-add")
                    .label(tr("common.add"))
                    .on_click(
                        cx.listener(|this, _, window, cx| this.open_speed_dial_add(window, cx)),
                    ),
            )
    }

    fn speed_dial_spots(&self, cx: &App) -> Vec<(SharedString, RowSpot)> {
        let people = self.app.read(cx).speed_dial.iter().enumerate();
        let spot = |(index, entry): (usize, &SpeedDialEntry)| {
            let top = LIST_PADDING + index as f32 * CALL_ROW_HEIGHT;
            let height = CALL_ROW_HEIGHT;
            (entry.user_id.clone().into(), RowSpot { top, height })
        };
        people.map(spot).collect()
    }

    fn on_speed_dial_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let rows = self.speed_dial_spots(cx);
        let Some(key) = self.speed_dial_cursor.key(event, &rows, window) else {
            return;
        };
        cx.stop_propagation();
        cx.notify();
        if let ListKey::Press(user_id) = key {
            self.app
                .update(cx, |state, cx| state.call_person(&user_id, false, cx));
        }
    }

    fn speed_dial_list(
        &self,
        rows: Vec<AnyElement>,
        spots: &[(SharedString, RowSpot)],
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let is_empty = rows.is_empty();
        let list = if is_empty {
            self.speed_dial_empty(cx).size_full()
        } else {
            v_flex()
                .px(px(PAGE_PADDING - 10.))
                .py(px(LIST_PADDING))
                .children(rows)
        };
        // Also without people: the keyboard stays here when the last one goes.
        let list = self
            .speed_dial_cursor
            .hold(
                list,
                ("calls-speed-dial-rows", tr("calls.page.speed_dial")),
                spots,
                &self.speed_dial_scroll,
                window,
                cx,
            )
            .on_key_down(cx.listener(Self::on_speed_dial_key));
        if is_empty {
            return div().child(list);
        }
        div().child(
            div()
                .id("calls-speed-dial-scroll")
                .size_full()
                .overflow_y_scrollbar()
                .track_scroll(&self.speed_dial_scroll)
                .child(list),
        )
    }

    fn speed_dial_column(
        &mut self,
        width: f32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let spots = self.speed_dial_spots(cx);
        self.speed_dial_cursor
            .follow(&spots, &self.speed_dial_scroll, window);
        let state = self.app.read(cx);
        let rows = state
            .speed_dial
            .iter()
            .map(|entry| {
                let has_keys = self.speed_dial_cursor.is_on(&entry.user_id, window);
                let row = speed_dial_row(&self.app, entry, has_keys, &state.directory);
                let key = SharedString::from(entry.user_id.clone());
                let go_to = move |page: &mut Self,
                                  _: &MouseDownEvent,
                                  _: &mut Window,
                                  _: &mut Context<Self>| {
                    page.speed_dial_cursor.go_to(key.clone())
                };
                after_right_click(row, cx.listener(go_to))
            })
            .collect::<Vec<_>>();
        let body = if self.adding_speed_dial {
            div().p(px(PAGE_PADDING)).child(self.speed_dial_adder(cx))
        } else {
            self.speed_dial_list(rows, &spots, window, cx)
        };
        v_flex()
            .debug_selector(|| CALLS_SPEED_DIAL_TAG.into())
            .track_focus(&self.speed_dial_focus)
            .on_any_mouse_down(|_, window, _| window.prevent_default())
            .w(px(width))
            .h_full()
            .flex_none()
            .child(
                h_flex()
                    .h(px(HISTORY_HEADER_HEIGHT))
                    .flex_none()
                    .pl(px(PAGE_PADDING))
                    .pr(px(PAGE_PADDING - 6.))
                    .items_center()
                    .justify_between()
                    .child(
                        read_heading("speed-dial-title", tr("calls.page.speed_dial"))
                            .text_size(theme::text_body())
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme::text()),
                    )
                    .child(
                        div()
                            .id("speed-dial-add")
                            .size(px(28.))
                            .flex()
                            .items_center()
                            .justify_center()
                            .rounded(px(6.))
                            .cursor_pointer()
                            .hover(|button| button.bg(theme::row_hover()))
                            .icon_button_named(tr("calls.page.speed_dial_add"))
                            .tab_stop_with_ring()
                            .child(symbol("person_add", 18., theme::text_soft()))
                            .on_press(cx.listener(|this, _, window, cx| {
                                this.open_speed_dial_add(window, cx)
                            })),
                    ),
            )
            .child(body.flex_1().min_h_0())
    }

    fn show_details(&mut self, row: CallRow, window: &mut Window, cx: &mut Context<Self>) {
        self.history_cursor.go_to(row.key.clone().into());
        if self.speed_dial_focus.contains_focused(window, cx) {
            self.history_cursor.focus(window, cx);
        }
        self.details = Some(row);
        cx.notify();
    }

    fn leave_details(&mut self, event: &ClickEvent, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(row) = self.details.take()
            && event.is_keyboard()
        {
            self.history_cursor.go_to(row.key.into());
            self.history_cursor.focus(window, cx);
        }
        cx.notify();
    }

    /// Takes the place of the speed dial, as in Teams.
    fn details_column(&self, row: &CallRow, width: f32, cx: &mut Context<Self>) -> Div {
        let state = self.app.read(cx);
        let can_call = !row.meeting && row.user_id.is_some();
        let (call_app, call_row) = (self.app.clone(), row.clone());
        let (chat_app, chat_row) = (self.app.clone(), row.clone());
        let line = |id: &'static str, text: String, color| {
            read_text(id, text)
                .text_center()
                .text_size(theme::text_label())
                .text_color(color)
        };
        v_flex()
            .debug_selector(|| CALLS_DETAILS_TAG.into())
            .w(px(width))
            .h_full()
            .flex_none()
            .child(
                h_flex()
                    .h(px(HISTORY_HEADER_HEIGHT))
                    .flex_none()
                    .px(px(PAGE_PADDING - 6.))
                    .items_center()
                    .gap(px(6.))
                    .child(
                        div()
                            .id("call-details-back")
                            .debug_selector(|| DETAILS_BACK_TAG.into())
                            .size(px(ROW_CALL_SIZE))
                            .flex()
                            .items_center()
                            .justify_center()
                            .rounded(px(6.))
                            .cursor_pointer()
                            .hover(|button| button.bg(theme::row_hover()))
                            .icon_button_named(tr("calls.meeting.back_to_form"))
                            .tab_stop_with_ring()
                            .child(icon(IconName::ArrowLeft, 16., theme::text_soft()))
                            .on_press(cx.listener(|this, event: &ClickEvent, window, cx| {
                                this.leave_details(event, window, cx)
                            })),
                    )
                    .child(
                        read_heading("call-details-title", tr("calls.page.details"))
                            .text_size(theme::text_body())
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme::text()),
                    ),
            )
            .child(
                v_flex()
                    .id("calls-details-scroll")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scrollbar()
                    .p(px(PAGE_PADDING))
                    .gap(px(8.))
                    .items_center()
                    .child(row_avatar(&state.directory, row, DETAILS_AVATAR_SIZE))
                    .child(
                        read_text("call-details-name", row.title.clone())
                            .text_center()
                            .text_size(theme::text_heading())
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme::text()),
                    )
                    .child(line(
                        "call-details-kind",
                        row.subline.clone(),
                        if row.missed {
                            theme::red_soft()
                        } else {
                            theme::text_soft()
                        },
                    ))
                    .child(line(
                        "call-details-when",
                        row.when_label.clone(),
                        theme::text_muted(),
                    ))
                    .child(
                        h_flex()
                            .pt(px(8.))
                            .gap(px(8.))
                            .flex_wrap()
                            .justify_center()
                            .when(can_call, |buttons| {
                                buttons.child(
                                    Button::new("call-details-call")
                                        .primary()
                                        .icon(IconName::Phone)
                                        .label(tr("common.call"))
                                        .on_click(move |_, _, cx| {
                                            call_app.update(cx, |state, cx| {
                                                state.call_back_from_history(&call_row, cx)
                                            })
                                        }),
                                )
                            })
                            .when(state.can_open_chat_of_call_row(row), |buttons| {
                                buttons.child(
                                    Button::new("call-details-chat")
                                        .icon(IconName::MessageSquare)
                                        .label(tr("calls.page.open_chat"))
                                        .on_click(move |_, _, cx| {
                                            chat_app.update(cx, |state, cx| {
                                                state.open_chat_of_call_row(&chat_row, cx)
                                            })
                                        }),
                                )
                            }),
                    ),
            )
    }

    fn dial_column(&self, window_width: f32, cx: &mut Context<Self>) -> Div {
        let picked = self.people.read(cx).chips().len();
        let callable = picked == 1;
        v_flex()
            .debug_selector(|| CALLS_DIAL_TAG.into())
            .w(px(dial_width(window_width)))
            .h_full()
            .flex_none()
            .p(px(PAGE_PADDING))
            .gap(px(12.))
            .child(
                div()
                    .debug_selector(|| CALLS_DIAL_TO_TAG.into())
                    .child(self.people.clone()),
            )
            .child(
                Button::new("calls-dial-call")
                    .w_full()
                    .h(px(CALL_BUTTON_HEIGHT))
                    .icon(IconName::Phone)
                    .label(tr("common.call"))
                    .when(callable, |button| button.primary())
                    .disabled(!callable)
                    .when(picked > 1, |button| {
                        button.tooltip(tr("calls.page.pick_one"))
                    })
                    .on_click(cx.listener(|this, _, window, cx| this.call_picked(window, cx))),
            )
    }

    fn history_spots(&self, cx: &App) -> Vec<(SharedString, RowSpot)> {
        let calls = self.app.read(cx).calls_list.calls();
        let spot = |(row, start, height): (&CallRow, f32, f32)| {
            let top = LIST_PADDING + start;
            (row.key.clone().into(), RowSpot { top, height })
        };
        calls.map(spot).collect()
    }

    fn call_with(&self, key: &str, cx: &App) -> Option<CallRow> {
        let mut calls = self.app.read(cx).calls_list.calls();
        calls.find_map(|(row, ..)| (row.key == key).then(|| row.clone()))
    }

    fn on_history_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let rows = self.history_spots(cx);
        let Some(key) = self.history_cursor.key(event, &rows, window) else {
            return;
        };
        cx.stop_propagation();
        cx.notify();
        if let ListKey::Press(pressed) = key
            && let Some(row) = self.call_with(&pressed, cx)
        {
            self.show_details(row, window, cx);
        }
    }

    fn history_row(&self, row: &CallRow, window: &Window, cx: &Context<Self>) -> AnyElement {
        let state = self.app.read(cx);
        let show_details = {
            let (page, row) = (cx.weak_entity(), row.clone());
            move |window: &mut Window, cx: &mut App| {
                page.update(cx, |page, cx| page.show_details(row.clone(), window, cx))
                    .ok();
            }
        };
        let drawn = call_row(
            &self.app,
            row,
            state.can_open_chat_of_call_row(row),
            (row.user_id.as_deref()).is_some_and(|user_id| state.on_speed_dial(user_id)),
            (self.details.as_ref()).is_some_and(|shown| shown.key == row.key),
            self.history_cursor.is_on(&row.key, window),
            &state.directory,
            show_details,
        );
        let key = SharedString::from(row.key.clone());
        after_right_click(
            drawn,
            cx.listener(move |page, _, _, _| page.history_cursor.go_to(key.clone())),
        )
    }

    /// The row with the keyboard is drawn wherever it is: a screen reader is on it.
    fn far_row_with_the_keys(
        &self,
        drawn: &[ListEntry],
        spots: &[(SharedString, RowSpot)],
        window: &Window,
        cx: &Context<Self>,
    ) -> Option<Div> {
        let key = self.history_cursor.row_with_the_keys(window)?;
        let is_drawn =
            |entry: &ListEntry| matches!(entry, ListEntry::Call(row) if row.key == **key);
        if drawn.iter().any(is_drawn) {
            return None;
        }
        let (_, spot) = spots.iter().find(|(row, _)| row == key)?;
        let row = self.call_with(key, cx)?;
        let place = div()
            .absolute()
            .top(px(spot.top))
            .left(px(PAGE_PADDING - 10.))
            .right(px(PAGE_PADDING - 10.));
        Some(place.child(self.history_row(&row, window, cx)))
    }

    fn history_list(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Stateful<Div> {
        let window_height = f32::from(window.viewport_size().height);
        let spots = self.history_spots(cx);
        self.history_cursor.follow(&spots, &self.scroll, window);
        let now = Utc::now();
        let offset = Local::now().offset().fix();
        if self.app.read(cx).calls_list.needs_rebuild(now, offset) {
            let app = self.app.clone();
            cx.defer(move |cx| app.update(cx, |state, cx| state.rebuild_calls_list(cx)));
        }
        let top = -f32::from(scroll_offset(&self.scroll).y);
        let measured = f32::from(self.scroll.bounds().size.height);
        let height = if measured > 1. {
            measured
        } else {
            window_height.max(FALLBACK_VIEWPORT)
        };
        let state = self.app.read(cx);
        let visible = state
            .calls_list
            .window(top - VIEWPORT_MARGIN, top + height + VIEWPORT_MARGIN);
        let mut list = v_flex()
            .w_full()
            .px(px(PAGE_PADDING - 10.))
            .py(px(LIST_PADDING));
        if visible.before > 0. {
            list = list.child(div().h(px(visible.before)).flex_none());
        }
        let entries = &state.calls_list.entries()[visible.range.clone()];
        for entry in entries {
            list = list.child(match entry {
                ListEntry::Empty(text) => empty_row(text),
                ListEntry::Expired => expired_row(),
                ListEntry::Call(row) => self.history_row(row, window, cx),
            });
        }
        if visible.after > 0. {
            list = list.child(div().h(px(visible.after)).flex_none());
        }
        list = list.children(self.far_row_with_the_keys(entries, &spots, window, cx));
        self.history_cursor
            .hold(
                list,
                ("calls-history-rows", tr("calls.page.history")),
                &spots,
                &self.scroll,
                window,
                cx,
            )
            .on_key_down(cx.listener(Self::on_history_key))
    }

    fn history_column(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let filter = self.app.read(cx).calls_list.filter();
        v_flex()
            .debug_selector(|| CALLS_HISTORY_TAG.into())
            .flex_1()
            .min_w_0()
            .h_full()
            .child(
                // Filters that do not fit beside the title wrap under it.
                h_flex()
                    .min_h(px(HISTORY_HEADER_HEIGHT))
                    .flex_none()
                    .flex_wrap()
                    .px(px(PAGE_PADDING))
                    .py(px((HISTORY_HEADER_HEIGHT - HISTORY_FILTER_HEIGHT) / 2.))
                    .gap_x(px(16.))
                    .gap_y(px(8.))
                    .items_center()
                    .child(
                        // As tall as a filter: the title is as far from the top with
                        // the filters under it as with the filters beside it.
                        read_heading("calls-history-title", tr("calls.page.history"))
                            .debug_selector(|| CALLS_HISTORY_TITLE_TAG.into())
                            .h(px(HISTORY_FILTER_HEIGHT))
                            .flex()
                            .items_center()
                            .text_size(theme::text_body())
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme::text()),
                    )
                    .child(history_filters(&cx.weak_entity(), filter))
                    .child(history_search(&self.search)),
            )
            .child(with_top_edge(
                div()
                    .id("calls-history-scroll")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scrollbar()
                    .track_scroll(&self.scroll)
                    .child(self.history_list(window, cx)),
                &self.scroll,
                CALLS_SCROLL_DIVIDER,
            ))
    }
}

impl Render for CallsPage {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let window_width = f32::from(window.viewport_size().width);
        let wide = shows_speed_dial(window_width);
        v_flex()
            .debug_selector(|| "shell/islands/main".into())
            .flex_1()
            .w_full()
            .min_w_0()
            .h_full()
            .rounded(px(10.))
            .bg(theme::surface())
            .overflow_hidden()
            .child(
                h_flex()
                    .h(px(HEADER_HEIGHT))
                    .flex_none()
                    .px(px(PAGE_PADDING))
                    .gap(px(8.))
                    .items_center()
                    .child(
                        read_heading("calls-title", tr("calls.page.title"))
                            .text_size(theme::text_heading())
                            .font_weight(FontWeight::BOLD)
                            .text_color(theme::text()),
                    )
                    .child(div().flex_1())
                    .when(self.app.read(cx).supports_contacts(), |header| {
                        header.child(
                            Button::new("calls-view-contacts")
                                .debug_selector(|| "calls-view-contacts".into())
                                .label(tr("contacts.view"))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.app.update(cx, |state, cx| state.open_contacts(cx));
                                })),
                        )
                    })
                    .when(!wide, |header| {
                        header.child(
                            Button::new("calls-speed-dial-toggle")
                                .debug_selector(|| CALLS_SPEED_DIAL_TOGGLE_TAG.into())
                                .ghost()
                                .icon(IconName::Users)
                                .label(tr("calls.page.speed_dial"))
                                .selected(self.speed_dial_open)
                                .toggled(self.speed_dial_open)
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.speed_dial_open = !this.speed_dial_open;
                                    this.details = None;
                                    cx.notify();
                                })),
                        )
                    }),
            )
            .child(div().w_full().h(px(1.)).flex_none().bg(theme::border()))
            .child(
                h_flex()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .child(match self.details.as_ref().filter(|_| !wide) {
                        Some(row) => self.details_column(row, dial_width(window_width), cx),
                        None if !wide && self.speed_dial_open => {
                            self.speed_dial_column(dial_width(window_width), window, cx)
                        }
                        None => self.dial_column(window_width, cx),
                    })
                    .child(div().w(px(1.)).h_full().flex_none().bg(theme::border()))
                    .child(self.history_column(window, cx))
                    .when(wide, |columns| {
                        columns
                            .child(div().w(px(1.)).h_full().flex_none().bg(theme::border()))
                            .child(match self.details.as_ref() {
                                Some(row) => self.details_column(row, SPEED_DIAL_WIDTH, cx),
                                None => self.speed_dial_column(SPEED_DIAL_WIDTH, window, cx),
                            })
                    }),
            )
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use gpui_kit::{
        AppContext as _, Modifiers, MouseButton, TestAppContext, VisualTestContext, WindowOptions,
        px, size,
    };
    use store::Store;

    use super::{
        CALLS_DETAILS_TAG, CALLS_SPEED_DIAL_TAG, CALLS_SPEED_DIAL_TOGGLE_TAG, CallsPage,
        DETAILS_BACK_TAG,
    };
    use crate::app_state::{AppState, Mode};
    use crate::call::ListEntry;

    #[gpui_kit::test]
    fn a_click_on_a_call_shows_its_details_and_calls_nobody(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let store = Arc::new(Store::open_in_memory().unwrap());
        let mode = Mode {
            demo: true,
            ..Mode::default()
        };
        let app = cx.new(|_| AppState::new(store, mode));
        app.update(cx, |state, cx| {
            state.refresh_call_history(cx);
            state.rebuild_calls_list(cx);
        });
        let page_app = app.clone();
        let (handle, _) = cx.update(|cx| {
            gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                cx.new(|cx| CallsPage::new(page_app, window, cx))
            })
            .unwrap()
        });
        let mut visual = VisualTestContext::from_window(handle, cx);
        visual.simulate_resize(size(px(1400.), px(900.)));
        visual.run_until_parked();
        let click = |visual: &mut VisualTestContext, tag: &'static str| {
            let bounds = visual.debug_bounds(tag).expect(tag);
            visual.simulate_click(bounds.center(), Modifiers::default());
            visual.run_until_parked();
        };
        click(&mut visual, "call-demo-call-2");
        assert!(visual.debug_bounds(CALLS_DETAILS_TAG).is_some());
        assert!(visual.debug_bounds(CALLS_SPEED_DIAL_TAG).is_none());
        app.read_with(&visual, |state, _| assert!(state.call.is_none()));
        click(&mut visual, DETAILS_BACK_TAG);
        assert!(visual.debug_bounds(CALLS_SPEED_DIAL_TAG).is_some());

        visual.simulate_resize(size(px(1000.), px(900.)));
        visual.run_until_parked();
        assert!(visual.debug_bounds(CALLS_SPEED_DIAL_TAG).is_none());
        click(&mut visual, CALLS_SPEED_DIAL_TOGGLE_TAG);
        assert!(visual.debug_bounds(CALLS_SPEED_DIAL_TAG).is_some());
        click(&mut visual, CALLS_SPEED_DIAL_TOGGLE_TAG);
        assert!(visual.debug_bounds(CALLS_SPEED_DIAL_TAG).is_none());
    }

    #[gpui_kit::test]
    fn the_details_of_a_call_close_when_that_call_is_deleted(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let store = Arc::new(Store::open_in_memory().unwrap());
        let mode = Mode {
            demo: true,
            ..Mode::default()
        };
        let app = cx.new(|_| AppState::new(store, mode));
        app.update(cx, |state, cx| {
            state.refresh_call_history(cx);
            state.rebuild_calls_list(cx);
        });
        let page_app = app.clone();
        let (handle, _) = cx.update(|cx| {
            gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                cx.new(|cx| CallsPage::new(page_app, window, cx))
            })
            .unwrap()
        });
        let mut visual = VisualTestContext::from_window(handle, cx);
        visual.simulate_resize(size(px(1400.), px(900.)));
        visual.run_until_parked();
        let row = visual.debug_bounds("call-demo-call-2").unwrap();
        visual.simulate_click(row.center(), Modifiers::default());
        visual.run_until_parked();
        assert!(visual.debug_bounds(CALLS_DETAILS_TAG).is_some());
        // Delete is the last item of the menu.
        let delete = |visual: &mut VisualTestContext, tag: &'static str| {
            let position = visual.debug_bounds(tag).expect(tag).center();
            visual.simulate_mouse_down(position, MouseButton::Right, Modifiers::default());
            visual.simulate_mouse_up(position, MouseButton::Right, Modifiers::default());
            visual.run_until_parked();
            visual.simulate_keystrokes("up enter");
            visual.run_until_parked();
        };
        delete(&mut visual, "call-demo-call-1");
        assert!(visual.debug_bounds("call-demo-call-1").is_none());
        assert!(visual.debug_bounds(CALLS_DETAILS_TAG).is_some());
        delete(&mut visual, "call-demo-call-2");
        assert!(visual.debug_bounds("call-demo-call-2").is_none());
        assert!(visual.debug_bounds(CALLS_DETAILS_TAG).is_none());
    }

    #[gpui_kit::test]
    fn the_search_filters_the_history_until_the_page_is_built_again(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let store = Arc::new(Store::open_in_memory().unwrap());
        let mode = Mode {
            demo: true,
            ..Mode::default()
        };
        let app = cx.new(|_| AppState::new(store, mode));
        app.update(cx, |state, cx| {
            state.refresh_call_history(cx);
            state.rebuild_calls_list(cx);
        });
        let page_app = app.clone();
        let (handle, page) = cx.update(|cx| {
            gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                cx.new(|cx| CallsPage::new(page_app, window, cx))
            })
            .unwrap()
        });
        let mut visual = VisualTestContext::from_window(handle, cx);
        visual.simulate_resize(size(px(1400.), px(900.)));
        visual.run_until_parked();
        let entries = |visual: &VisualTestContext| {
            app.read_with(visual, |state, _| state.calls_list.entries().to_vec())
        };
        let all = entries(&visual);
        let search = page.read_with(&visual, |page, _| page.search.clone());
        visual.update(|window, cx| search.update(cx, |state, cx| state.focus(window, cx)));
        visual.simulate_input("nobody has this name");
        visual.run_until_parked();
        assert!(matches!(entries(&visual)[0], ListEntry::Empty(_)));
        visual.update(|window, cx| {
            let app = app.clone();
            cx.new(|cx| CallsPage::new(app, window, cx))
        });
        assert_eq!(entries(&visual), all);
    }
}
