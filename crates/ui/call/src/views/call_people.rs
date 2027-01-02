use std::rc::Rc;

use app_ui_kit::key_stops::with_stops_in_view;
use app_ui_kit::list_cursor::TabStop as _;
use app_ui_kit::spoken::{SpokenControl as _, counted, joined};
use gpui_kit::assets::IconName;
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::{
    Sizable as _,
    button::{Button, ButtonVariants as _},
    h_flex,
    input::{Input, InputState},
    menu::{DropdownMenu as _, PopupMenu, PopupMenuItem},
    tooltip::Tooltip,
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::avatar::person_avatar;
use super::call_banner::{banner_text, call_banner};
use super::call_extras::open_invite_picker;
use super::call_organizer::tile_menu;
use super::call_toolbar::{counted_tool_face, more_for, on_tool_click, reached_by_tab};
use super::camera_menu::MENU_WIDTH;
use super::confirm_meeting_action::{MeetingAction, confirm_meeting_action};
use super::covers::Covers;
use super::label_reason_dialog::ask_label_reason;
use super::meeting_options::{EditOptions, meeting_options_body};
use super::rename_self::{edited_mark, own_name, rename_item, spoken_name};
use super::scroll_edge::with_top_edge;
use super::widgets::{Corner, corner_badge_at, count_badge, icon};
use crate::app_state::AppState;
use crate::call::{
    ActiveCall, CallKind, CallModel, PeopleSections, PersonRow, TransferCandidate, people_count,
    people_sections,
};
use crate::fuzzy;
use crate::i18n::{tr, tr_with};
use crate::theme::{self, ElevatedSurface as _};

const HEADER_HEIGHT: f32 = 48.;
const PEOPLE_SCROLL_DIVIDER: &str = "shell/islands/main/call-people/divider-scroll";
const ROW_HEIGHT: f32 = 44.;
const AVATAR_SIZE: f32 = 28.;
const MORE_SIZE: f32 = 24.;
const SECTION_HEIGHT: f32 = 32.;
const SEARCH_HEIGHT: f32 = 32.;
const MAX_OTHERS: usize = 6;
const NAME_LIMIT: usize = 26;
const STATE_ICON: f32 = 15.;
const DIALOG_WIDTH: f32 = 460.;
const DIALOG_BACKDROP: f32 = 0.55;
const HANDS_BADGE_RISE: f32 = 9.;

fn dark_text() -> Hsla {
    hsla(0., 0., 0.08, 1.)
}

pub fn people_button(app: &Entity<AppState>, model: &CallModel, open: bool) -> Stateful<Div> {
    let app = app.clone();
    let raised_hands = model.raised_hands();
    let count = people_count(model);
    let button = counted_tool_face(
        "call-people",
        IconName::Users,
        tr("calls.people.title"),
        open,
        (count > 0).then_some(count),
    )
    .relative()
    .tooltip(move |window, cx| {
        Tooltip::new(if open {
            tr("calls.people.close_list")
        } else {
            tr("calls.people.show")
        })
        .build(window, cx)
    })
    .when(raised_hands > 0, |button| {
        button.child(
            // Raised above the head count beside the icon.
            corner_badge_at(Corner::TopRight, 4., HANDS_BADGE_RISE)
                .child(count_badge(raised_hands as u32, false)),
        )
    });
    let name = joined([
        match count {
            0 => tr("calls.people.title"),
            count => counted(&tr("calls.people.title"), count),
        },
        hands_words(raised_hands),
    ]);
    let button = button.aria_toggled(Toggled::from(open));
    on_tool_click(reached_by_tab(button), name.into(), move |_, _, cx| {
        app.update(cx, |state, cx| state.toggle_call_people(cx))
    })
}

fn hands_words(raised: usize) -> String {
    if raised == 0 {
        return String::new();
    }
    tr_with(
        "calls.people.hands_count",
        &[("count", &raised.to_string())],
    )
}

pub fn lock_chip(model: &CallModel) -> Option<AnyElement> {
    model.capability.locked.then(|| {
        h_flex()
            .id("call-lock-chip")
            .text_reading(tr("calls.people.locked"))
            .h(px(24.))
            .px(px(8.))
            .gap(px(4.))
            .flex_none()
            .items_center()
            .rounded_full()
            .bg(theme::amber())
            .text_color(dark_text())
            .text_size(theme::text_small())
            .font_weight(FontWeight::SEMIBOLD)
            .child(icon(IconName::Lock, 13., dark_text()))
            .child(tr("calls.people.locked"))
            .into_any_element()
    })
}

pub fn lock_banner(app: &Entity<AppState>, model: &CallModel) -> Option<AnyElement> {
    if !model.capability.locked || !model.organizes_meeting() {
        return None;
    }
    let app = app.clone();
    Some(
        call_banner("call-lock-banner", theme::surface_raised(), theme::text())
            .child(banner_text(tr("calls.people.locked_detail")))
            .child(
                Button::new("call-lock-unlock")
                    .label(tr("calls.people.unlock"))
                    .on_click(move |_, _, cx| {
                        app.update(cx, |state, cx| state.set_call_lock(false, cx))
                    }),
            )
            .into_any_element(),
    )
}

fn people_menu(popup: PopupMenu, app: &Entity<AppState>, model: &CallModel) -> PopupMenu {
    let popup = popup.min_w(px(MENU_WIDTH));
    if !model.organizes_meeting() {
        return popup;
    }
    let capability = model.capability;
    let (mute_app, lock_app, mic_app, camera_app, options_app) = (
        app.clone(),
        app.clone(),
        app.clone(),
        app.clone(),
        app.clone(),
    );
    popup
        .item(
            PopupMenuItem::new(tr("calls.people.mute_all"))
                .icon(IconName::MicOff)
                .on_click(move |_, window, cx| {
                    confirm_meeting_action(&mute_app, MeetingAction::MuteAll, window, cx)
                }),
        )
        .item(
            PopupMenuItem::new(if capability.locked {
                tr("calls.people.unlock_meeting")
            } else {
                tr("calls.people.lock_meeting")
            })
            .icon(if capability.locked {
                IconName::LockOpen
            } else {
                IconName::Lock
            })
            .on_click(move |_, window, cx| {
                if !capability.locked {
                    return confirm_meeting_action(&lock_app, MeetingAction::Lock, window, cx);
                }
                lock_app.update(cx, |state, cx| state.set_call_lock(false, cx))
            }),
        )
        .item(
            PopupMenuItem::new(if capability.attendee_mic_off {
                tr("calls.people.allow_attendee_mic")
            } else {
                tr("calls.people.disable_attendee_mic")
            })
            .icon(IconName::MicOff)
            .on_click(move |_, _, cx| {
                mic_app.update(cx, |state, cx| {
                    state.set_call_attendee_restrictions(
                        !capability.attendee_mic_off,
                        capability.attendee_camera_off,
                        cx,
                    )
                })
            }),
        )
        .item(
            PopupMenuItem::new(if capability.attendee_camera_off {
                tr("calls.people.allow_attendee_camera")
            } else {
                tr("calls.people.disable_attendee_camera")
            })
            .icon(IconName::VideoOff)
            .on_click(move |_, _, cx| {
                camera_app.update(cx, |state, cx| {
                    state.set_call_attendee_restrictions(
                        capability.attendee_mic_off,
                        !capability.attendee_camera_off,
                        cx,
                    )
                })
            }),
        )
        .separator()
        .item(
            PopupMenuItem::new(tr("calls.people.meeting_options_menu"))
                .icon(IconName::Settings)
                .on_click(move |_, _, cx| {
                    options_app.update(cx, |state, cx| state.open_meeting_options(cx))
                }),
        )
}

fn has_people_menu(model: &CallModel) -> bool {
    model.organizes_meeting()
}

fn panel_header(app: &Entity<AppState>, state: &AppState, model: &CallModel, count: usize) -> Div {
    let (invite_app, menu_app, close_app) = (app.clone(), app.clone(), app.clone());
    let title = tr_with(
        "calls.people.people_count",
        &[("count", &count.to_string())],
    );
    h_flex()
        .w_full()
        .h(px(HEADER_HEIGHT))
        .flex_none()
        .pl(px(20.))
        .pr(px(12.))
        .gap(px(8.))
        .items_center()
        .child(
            div()
                .flex_1()
                .min_w_0()
                .id("title")
                .heading_reading(title.clone())
                .truncate()
                .text_size(px(15.))
                .font_weight(FontWeight::SEMIBOLD)
                .child(title),
        )
        .when(state.can_invite_to(model), |header| {
            header.child(
                Button::new("call-people-invite")
                    .label(tr("common.invite"))
                    .icon(IconName::UserPlus)
                    .xsmall()
                    .on_click(move |_, window, cx| open_invite_picker(&invite_app, window, cx)),
            )
        })
        .when(has_people_menu(model), |header| {
            header.child(
                Button::new("call-people-more")
                    .icon(IconName::Ellipsis)
                    .ghost()
                    .xsmall()
                    .tooltip(tr("calls.people.more"))
                    .dropdown_menu_with_anchor(Anchor::TopRight, move |popup, _, cx| {
                        let state = menu_app.read(cx);
                        let Some(call) = state.call.as_ref() else {
                            return popup;
                        };
                        people_menu(popup, &menu_app, &call.model)
                    }),
            )
        })
        .child(
            div()
                .id("call-people-close")
                .size(px(28.))
                .flex()
                .flex_none()
                .items_center()
                .justify_center()
                .rounded(px(7.))
                .cursor_pointer()
                .hover(|button| button.bg(theme::row_hover()))
                .tab_stop_with_ring_inside()
                .button_named(tr("calls.people.close_list"))
                .tooltip(|window, cx| Tooltip::new(tr("calls.people.close_list")).build(window, cx))
                .child(icon(IconName::Close, 14., theme::text_muted()))
                .on_press(move |_, _, cx| {
                    close_app.update(cx, |state, cx| state.toggle_call_people(cx))
                }),
        )
}

fn section_header(id: &'static str, title: String, action: Option<AnyElement>) -> Div {
    h_flex()
        .w_full()
        .h(px(SECTION_HEIGHT))
        .flex_none()
        .px(px(20.))
        .items_center()
        .justify_between()
        .text_size(theme::text_small())
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(theme::text_muted())
        .child(div().id(id).heading_reading(title.clone()).child(title))
        .children(action)
}

fn hand_badge(position: usize) -> Div {
    h_flex()
        .h(px(20.))
        .px(px(6.))
        .gap(px(3.))
        .flex_none()
        .items_center()
        .rounded_full()
        .bg(theme::amber())
        .text_color(dark_text())
        .text_size(theme::text_caption())
        .font_weight(FontWeight::SEMIBOLD)
        .child(icon(IconName::Hand, 11., dark_text()))
        .child(position.to_string())
}

fn mic_icon(row: &PersonRow) -> impl IntoElement {
    if row.mic_blocked {
        icon(IconName::MicOff, STATE_ICON, theme::red())
    } else if row.muted {
        icon(IconName::MicOff, STATE_ICON, theme::text_muted())
    } else {
        icon(IconName::Mic, STATE_ICON, theme::text())
    }
}

fn camera_icon(row: &PersonRow) -> impl IntoElement {
    if row.camera_blocked {
        icon(IconName::VideoOff, STATE_ICON, theme::red())
    } else if row.camera_on {
        icon(IconName::Video, STATE_ICON, theme::text())
    } else {
        icon(IconName::VideoOff, STATE_ICON, theme::text_muted())
    }
}

/// Everything a row of the list shows about a person.
fn row_words(name: &str, subtitle: Option<&str>, row: &PersonRow) -> String {
    let hand = row.hand.map(|position| {
        tr_with(
            "calls.chrome.hand_position",
            &[("position", &position.to_string())],
        )
    });
    let muted = !row.on_hold && (row.muted || row.mic_blocked);
    let muted = muted.then(|| tr("calls.people.muted"));
    let camera_on = !row.on_hold && row.camera_on && !row.camera_blocked;
    let camera_on = camera_on.then(|| tr("calls.people.camera_on"));
    joined([
        name.to_owned(),
        subtitle.unwrap_or_default().to_owned(),
        hand.unwrap_or_default(),
        muted.unwrap_or_default(),
        camera_on.unwrap_or_default(),
    ])
}

fn person_row(
    app: &Entity<AppState>,
    state: &AppState,
    section: &'static str,
    row: &PersonRow,
) -> AnyElement {
    let group = SharedString::from(format!("call-people-{section}-{}", row.mri));
    let user_id = row.user_id.clone().or_else(|| {
        row.own
            .then(|| state.directory.me.as_ref().map(|me| me.user_id.clone()))
            .flatten()
    });
    let me = state.directory.me.as_ref().filter(|_| row.own);
    let avatar_name = me.map_or(row.name.as_str(), |me| me.display_name.as_str());
    let subtitle = if row.ringing {
        Some(tr("calls.people.ringing"))
    } else if row.on_hold {
        Some(tr("calls.chrome.on_hold"))
    } else {
        row.label.map(str::to_owned)
    };
    let (more_app, more_mri, more_name) = (app.clone(), row.mri.clone(), row.name.clone());
    let model = state.call.as_ref().map(|call| &call.model);
    let name = match model.filter(|_| row.own) {
        Some(model) => own_name(model, NAME_LIMIT),
        None => (state.directory).tagged_name(&row.mri, &row.name, NAME_LIMIT),
    };
    let own = row.own;
    let has_menu = !own || model.is_some_and(CallModel::can_rename_self);
    h_flex()
        .id(SharedString::from(format!(
            "call-people-row-{section}-{}",
            row.mri
        )))
        .group_named(row_words(
            &spoken_name(&name, row.renamed),
            subtitle.as_deref(),
            row,
        ))
        .group(group.clone())
        .w_full()
        .h(px(ROW_HEIGHT))
        .flex_none()
        .px(px(20.))
        .gap(px(8.))
        .items_center()
        .hover(|row| row.bg(theme::row_hover()))
        .child(person_avatar(
            &state.directory,
            user_id.as_deref(),
            avatar_name,
            AVATAR_SIZE,
        ))
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .child(
                    h_flex()
                        .gap(px(4.))
                        .items_center()
                        .text_size(theme::text_label())
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(div().min_w_0().truncate().child(name.clone()))
                        .children(row.renamed.then(|| edited_mark(theme::text_muted()))),
                )
                .children(subtitle.map(|text| {
                    div()
                        .truncate()
                        .text_size(theme::text_caption())
                        .text_color(theme::text_muted())
                        .child(text)
                })),
        )
        .children(row.hand.map(hand_badge))
        .when(!row.on_hold, |line| {
            line.child(mic_icon(row)).child(camera_icon(row))
        })
        .child(
            div()
                .size(px(MORE_SIZE))
                .flex_none()
                .when(has_menu, |slot| {
                    slot.opacity(0.)
                        .group_hover(group, |slot| slot.opacity(1.))
                        .child(
                            Button::new(SharedString::from(format!(
                                "call-people-more-{section}-{}",
                                row.mri
                            )))
                            .icon(IconName::Ellipsis)
                            .ghost()
                            .xsmall()
                            .size(px(MORE_SIZE))
                            .accessibility_label(more_for(&name))
                            .tooltip(tr("calls.people.more"))
                            .dropdown_menu_with_anchor(
                                Anchor::TopRight,
                                move |popup, _, cx| {
                                    if own {
                                        return popup.item(rename_item(&more_app));
                                    }
                                    let state = more_app.read(cx);
                                    let Some(call) = state.call.as_ref() else {
                                        return popup;
                                    };
                                    tile_menu(
                                        popup,
                                        &more_app,
                                        &call.model,
                                        &more_mri,
                                        &more_name,
                                        false,
                                    )
                                },
                            ),
                        )
                }),
        )
        .into_any_element()
}

fn lobby_section(
    app: &Entity<AppState>,
    state: &AppState,
    sections: &PeopleSections,
) -> Option<Div> {
    if sections.lobby.is_empty() {
        return None;
    }
    let admit_all_app = app.clone();
    let action = Button::new("call-people-admit-all")
        .label(tr("calls.people.admit_all"))
        .ghost()
        .xsmall()
        .on_click(move |_, window, cx| {
            confirm_meeting_action(&admit_all_app, MeetingAction::AdmitAll, window, cx)
        })
        .into_any_element();
    Some(
        v_flex()
            .w_full()
            .child(section_header(
                "lobby",
                tr_with(
                    "calls.people.lobby_count",
                    &[("count", &sections.lobby.len().to_string())],
                ),
                Some(action),
            ))
            .children(sections.lobby.iter().map(|guest| {
                let (admit_app, deny_app) = (app.clone(), app.clone());
                let (admit_mri, deny_mri) = (guest.mri.clone(), guest.mri.clone());
                let name = state
                    .directory
                    .tagged_name(&guest.mri, &guest.name, NAME_LIMIT);
                h_flex()
                    .id(SharedString::from(format!(
                        "call-people-lobby-{}",
                        guest.mri
                    )))
                    .group_named(name.clone())
                    .w_full()
                    .h(px(ROW_HEIGHT))
                    .flex_none()
                    .px(px(20.))
                    .gap(px(8.))
                    .items_center()
                    .child(person_avatar(
                        &state.directory,
                        guest.user_id.as_deref(),
                        &guest.name,
                        AVATAR_SIZE,
                    ))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(theme::text_label())
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(name.clone()),
                    )
                    .child(
                        Button::new(SharedString::from(format!(
                            "call-people-admit-{}",
                            guest.mri
                        )))
                        .label(tr("common.admit"))
                        .accessibility_label(joined([tr("common.admit"), name.clone()]))
                        .xsmall()
                        .on_click(move |_, _, cx| {
                            admit_app.update(cx, |state, cx| {
                                state.admit_call_guest(admit_mri.clone(), cx)
                            })
                        }),
                    )
                    .child(
                        Button::new(SharedString::from(format!(
                            "call-people-deny-{}",
                            guest.mri
                        )))
                        .label(tr("common.deny"))
                        .accessibility_label(joined([tr("common.deny"), name]))
                        .ghost()
                        .xsmall()
                        .on_click(move |_, _, cx| {
                            deny_app
                                .update(cx, |state, cx| state.deny_call_guest(deny_mri.clone(), cx))
                        }),
                    )
            })),
    )
}

pub struct PeopleSearch {
    pub input: Entity<InputState>,
    pub query: String,
}

fn search_field(search: &Entity<InputState>) -> Div {
    div().w_full().flex_none().px(px(12.)).pb(px(8.)).child(
        search_box(search, SEARCH_HEIGHT)
            .debug_selector(|| "call-people-search".into())
            .w_full(),
    )
}

pub(super) fn search_box(search: &Entity<InputState>, height: f32) -> Div {
    h_flex()
        .h(px(height))
        .px(px(8.))
        .gap(px(6.))
        .items_center()
        .rounded(px(6.))
        .bg(theme::surface_raised())
        .child(icon(IconName::Search, 14., theme::text_muted()))
        .child(
            div().flex_1().min_w_0().child(
                Input::new(search)
                    .appearance(false)
                    .bordered(false)
                    .cleanable(true),
            ),
        )
}

fn other_row(
    app: &Entity<AppState>,
    state: &AppState,
    person: TransferCandidate,
    search: Option<&PeopleSearch>,
) -> Stateful<Div> {
    let (app, search) = (app.clone(), search.map(|search| search.input.clone()));
    let name = person.name.clone();
    h_flex()
        .id(SharedString::from(format!(
            "call-people-other-{}-{}",
            person.mri, person.chat_id
        )))
        .group_named(name.clone())
        .w_full()
        .h(px(ROW_HEIGHT))
        .flex_none()
        .px(px(20.))
        .gap(px(8.))
        .items_center()
        .child(person_avatar(
            &state.directory,
            person.user_id.as_deref(),
            &name,
            AVATAR_SIZE,
        ))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .text_size(theme::text_label())
                .font_weight(FontWeight::SEMIBOLD)
                .child(name.clone()),
        )
        .child(
            Button::new(SharedString::from(format!(
                "call-people-invite-{}",
                person.mri
            )))
            .label(tr("common.invite"))
            .accessibility_label(joined([tr("common.invite"), name]))
            .xsmall()
            .on_click(move |_, window, cx| {
                if let Some(search) = &search {
                    search.update(cx, |search, cx| search.set_value("", window, cx));
                }
                app.update(cx, |state, cx| state.invite_call_person(person.clone(), cx))
            }),
        )
}

pub fn people_panel(
    app: &Entity<AppState>,
    state: &AppState,
    call: &ActiveCall,
    search: Option<&PeopleSearch>,
) -> Option<AnyElement> {
    call.people_open.then_some(())?;
    let model = &call.model;
    let query = search.map_or("", |search| search.query.trim());
    let sections = people_sections(model).found(query);
    let others = if query.is_empty() || !state.can_invite_to(model) {
        Vec::new()
    } else {
        let candidates: Vec<(String, TransferCandidate)> = state
            .invite_candidates()
            .into_iter()
            .map(|candidate| (candidate.name.clone(), candidate))
            .collect();
        fuzzy::rank(query, &candidates, MAX_OTHERS)
    };
    let nobody = !query.is_empty()
        && others.is_empty()
        && sections.groups.is_empty()
        && (sections.lobby.is_empty() || !model.can_admit());
    let lower_all = model.can_lower_hands().then(|| {
        let app = app.clone();
        Button::new("call-people-lower-all")
            .label(tr("calls.people.lower_all"))
            .ghost()
            .xsmall()
            .on_click(move |_, window, cx| {
                confirm_meeting_action(&app, MeetingAction::LowerHands, window, cx)
            })
            .into_any_element()
    });
    let people = v_flex()
        .w_full()
        .pb(px(12.))
        .children(
            model
                .can_admit()
                .then(|| lobby_section(app, state, &sections))
                .flatten(),
        )
        .when(!sections.hands.is_empty(), |list| {
            list.child(section_header(
                "hands",
                tr_with(
                    "calls.people.hands_count",
                    &[("count", &sections.hands.len().to_string())],
                ),
                lower_all,
            ))
            .children(
                sections
                    .hands
                    .iter()
                    .map(|row| person_row(app, state, "hands", row)),
            )
        })
        .children(sections.groups.iter().map(|group| {
            v_flex()
                .w_full()
                .child(section_header(
                    group.title,
                    format!("{} ({})", group.title, group.rows.len()),
                    None,
                ))
                .children(
                    group
                        .rows
                        .iter()
                        .map(|row| person_row(app, state, "group", row)),
                )
        }))
        .when(!others.is_empty(), |list| {
            let title = if matches!(model.kind, CallKind::Meeting) {
                tr("calls.people.not_in_meeting")
            } else {
                tr("calls.people.not_in_call")
            };
            list.child(section_header("others", title, None)).children(
                others
                    .into_iter()
                    .map(|person| other_row(app, state, person, search)),
            )
        })
        .when(nobody, |list| {
            list.child(
                div()
                    .id("no-results")
                    .text_reading(tr("calls.people.no_results"))
                    .px(px(20.))
                    .py(px(12.))
                    .text_size(theme::text_label())
                    .text_color(theme::text_muted())
                    .child(tr("calls.people.no_results")),
            )
        });
    let body = div()
        .id("call-people-list")
        .flex_1()
        .min_h_0()
        .w_full()
        .overflow_y_scrollbar()
        .track_scroll(&call.people_scroll)
        .child(with_stops_in_view(
            "call-people-stops",
            &call.people_scroll,
            people,
        ));
    Some(
        v_flex()
            .id("call-people-panel")
            .debug_selector(|| "shell/islands/main/call-people".into())
            .size_full()
            .flex_shrink(1.)
            .min_w_0()
            .rounded(px(10.))
            .overflow_hidden()
            .bg(theme::surface())
            .child(panel_header(app, state, model, sections.count))
            .children(search.map(|search| search_field(&search.input)))
            .child(with_top_edge(
                body,
                &call.people_scroll,
                PEOPLE_SCROLL_DIVIDER,
            ))
            .into_any_element(),
    )
}

pub fn options_dialog(
    app: &Entity<AppState>,
    call: &ActiveCall,
    covers: &Covers,
) -> Option<AnyElement> {
    let dialog = call.options_dialog.as_ref()?;
    let (close_app, cancel_app, save_app) = (app.clone(), app.clone(), app.clone());
    let edit_app = app.clone();
    let edit_options: EditOptions = Rc::new(move |edit, cx| {
        edit_app.update(cx, |state, cx| state.edit_meeting_options(edit, cx))
    });
    let can_save = dialog.can_save();
    let save = Button::new("options-save")
        .label(if dialog.saving {
            tr("calls.options.saving")
        } else {
            tr("common.save")
        })
        .when(!can_save, |button| button.opacity(0.4))
        .on_click(move |_, window, cx| {
            if !can_save {
                return;
            }
            if !save_app.read(cx).label_reason_missing() {
                save_app.update(cx, |state, cx| state.save_meeting_options(cx));
                return;
            }
            let app = save_app.clone();
            ask_label_reason(window, cx, move |reason, _, cx| {
                app.update(cx, |state, cx| state.save_with_label_reason(reason, cx))
            });
        });
    let card = v_flex()
        .id("options-card")
        .role(Role::Dialog)
        .aria_label(tr("calls.options.title"))
        .w(px(DIALOG_WIDTH))
        .max_w(relative(1.))
        .max_h(relative(0.95))
        .p(px(16.))
        .gap(px(12.))
        .rounded(px(12.))
        .dialog_surface()
        .text_color(theme::text())
        .occlude()
        .child(
            div()
                .text_size(px(15.))
                .font_weight(FontWeight::SEMIBOLD)
                .child(tr("calls.options.title")),
        )
        .child(
            div()
                .id("options-scroll")
                .flex_1()
                .min_h_0()
                .overflow_y_scroll()
                .track_scroll(&call.options_scroll)
                .child(with_stops_in_view(
                    "options-stops",
                    &call.options_scroll,
                    meeting_options_body(&edit_options, dialog),
                )),
        )
        .child(
            h_flex()
                .w_full()
                .justify_end()
                .gap(px(8.))
                .child(
                    Button::new("options-cancel")
                        .label(tr("common.cancel"))
                        .ghost()
                        .on_click(move |_, _, cx| {
                            cancel_app.update(cx, |state, cx| state.close_meeting_options(cx))
                        }),
                )
                .child(save),
        );
    Some(
        div()
            .id("options-layer")
            .absolute()
            .top_0()
            .left_0()
            .size_full()
            .flex()
            .items_center()
            .justify_center()
            .child(
                div()
                    .id("options-backdrop")
                    .absolute()
                    .top_0()
                    .left_0()
                    .size_full()
                    .bg(black().opacity(DIALOG_BACKDROP))
                    .occlude()
                    .on_click(move |_, _, cx| {
                        close_app.update(cx, |state, cx| state.close_meeting_options(cx))
                    }),
            )
            .child(covers.meeting_options(card))
            .into_any_element(),
    )
}
