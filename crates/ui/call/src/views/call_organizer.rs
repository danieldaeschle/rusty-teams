use std::sync::Arc;
use std::time::Instant;

use app_ui_kit::list_cursor::TabStop as _;
use app_ui_kit::spoken::{SpokenControl as _, joined};
use calling::{CaptionState, HoldState, MeetingRole, Modality, VideoKey};
use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::dialog::DialogFooter;
use gpui_kit::component::menu::{ContextMenuExt as _, DropdownMenu as _, PopupMenu, PopupMenuItem};
use gpui_kit::component::popover::Popover;
use gpui_kit::component::{Sizable as _, WindowExt as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::avatar::person_avatar;
use super::call_banner::{banner_buttons, banner_text, call_banner};
use super::call_control_fold::{Foldable, FoldedControls, folded_items};
use super::call_extras::{effect_items, open_transfer_picker};
use super::call_record::{record_items, transcript_and_settings_items};
use super::call_toolbar::{more_for, split_chevron, tool_face, tool_trigger};
use super::call_view::{MUTE_BADGE_INSET, MUTE_BADGE_SIZE, chat_words};
use super::camera_menu::{CameraMenu, MENU_WIDTH, background_items};
use super::confirm_meeting_action::{MeetingAction, confirm_meeting_action};
use super::hand_badge::{RaisedHand, hand_badge, hand_outline};
use super::interpretation::open_interpretation_dialog;
use super::rename_self::{edited_mark, own_name, rename_item, spoken_name};
use super::widgets::{Corner, corner_badge, count_badge, icon};
use crate::app_state::AppState;
use crate::call::{CallModel, CaptionPosition, Focus, contain_size};
use crate::data::Directory;
use crate::i18n::{tr, tr_with};
use crate::notice::truncated;
use crate::theme::{self, ElevatedSurface as _};

pub const LOBBY_MUTE_TAG: &str = "call-lobby/mute";
const PILL_HEIGHT: f32 = 26.;
const LOBBY_LIST_WIDTH: f32 = 340.;
const LOBBY_NAME_LIMIT: usize = 28;
const CAPTION_WIDTH: f32 = 720.;
const CAPTION_BOTTOM: f32 = 16.;
/// From the top of the stage island; the call toolbar sits above it.
const CAPTION_TOP: f32 = 12.;
const CAPTION_FADE_SECONDS: f32 = 1.;
const CAPTION_BACKGROUND: f32 = 0.72;
const FOCUS_RADIUS: f32 = 12.;
const FOCUS_BORDER: f32 = 2.;
const PIN_CHIP: &str = "call/pin-chip";
const FOCUS_AVATAR: f32 = 140.;
const CHIP_HEIGHT: f32 = 24.;
const MORE_SIZE: f32 = 28.;
const MORE_INSET: f32 = 8.;
const MORE_GAP: f32 = 4.;
const NAME_LIMIT: usize = 32;

fn dark_text() -> Hsla {
    hsla(0., 0., 0.08, 1.)
}

pub(super) fn pill(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    filled: bool,
) -> Stateful<Div> {
    let label = label.into();
    pill_face(id, label.clone(), filled)
        .tab_stop_with_ring_inside()
        .button_named(label)
}

/// Looks like a pill, for a button that is already one to a screen reader.
fn pill_face(id: impl Into<ElementId>, label: SharedString, filled: bool) -> Stateful<Div> {
    let (background, foreground) = if filled {
        (dark_text(), theme::white())
    } else {
        (dark_text().opacity(0.12), dark_text())
    };
    div()
        .id(id)
        .h(px(PILL_HEIGHT))
        .px(px(12.))
        .flex()
        .flex_none()
        .max_w_full()
        .items_center()
        .rounded_full()
        .bg(background)
        .text_color(foreground)
        .text_size(theme::text_label())
        .font_weight(FontWeight::SEMIBOLD)
        .cursor_pointer()
        .hover(|button| button.opacity(0.85))
        .child(div().min_w_0().truncate().child(label))
}

pub fn lobby_text(waiting: usize) -> String {
    match waiting {
        1 => tr("calls.organizer.lobby_one"),
        count => tr_with(
            "calls.organizer.lobby_many",
            &[("count", &count.to_string())],
        ),
    }
}

fn lobby_list(app: &Entity<AppState>, guests: &[(String, String)]) -> Div {
    v_flex()
        .w(px(LOBBY_LIST_WIDTH))
        .gap(px(6.))
        .children(guests.iter().map(|(mri, name)| {
            let (admit_app, deny_app) = (app.clone(), app.clone());
            let (admit_mri, deny_mri) = (mri.clone(), mri.clone());
            h_flex()
                .id(SharedString::from(format!("lobby-guest-{mri}")))
                .group_named(name.clone())
                .w_full()
                .gap(px(8.))
                .items_center()
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_size(theme::text_body())
                        .child(name.clone()),
                )
                .child(
                    Button::new(SharedString::from(format!("lobby-admit-{mri}")))
                        .label(tr("common.admit"))
                        .accessibility_label(joined([tr("common.admit"), name.clone()]))
                        .on_click(move |_, _, cx| {
                            admit_app.update(cx, |state, cx| {
                                state.admit_call_guest(admit_mri.clone(), cx)
                            })
                        }),
                )
                .child(
                    Button::new(SharedString::from(format!("lobby-deny-{mri}")))
                        .label(tr("common.deny"))
                        .accessibility_label(joined([tr("common.deny"), name.clone()]))
                        .ghost()
                        .on_click(move |_, _, cx| {
                            deny_app
                                .update(cx, |state, cx| state.deny_call_guest(deny_mri.clone(), cx))
                        }),
                )
        }))
}

pub fn lobby_banner(
    app: &Entity<AppState>,
    model: &CallModel,
    directory: &Directory,
    list_open: bool,
) -> Option<AnyElement> {
    if !model.can_admit() {
        return None;
    }
    let guests: Vec<(String, String)> = model
        .lobby_guests()
        .into_iter()
        .map(|tile| {
            let name = directory.tagged_name(&tile.mri, &tile.name, LOBBY_NAME_LIMIT);
            (tile.mri.clone(), name)
        })
        .collect();
    if model.lobby_mute.is_shown() {
        let undo_app = app.clone();
        return Some(
            call_banner("call-lobby-muted", theme::surface_raised(), theme::text())
                .child(banner_text(tr("calls.organizer.lobby_muted")))
                .child(
                    Button::new("call-lobby-undo")
                        .label(tr("state.label.undo"))
                        .on_click(move |_, _, cx| {
                            undo_app.update(cx, |state, cx| state.mute_call_lobby(false, cx))
                        }),
                )
                .into_any_element(),
        );
    }
    if guests.is_empty() || model.lobby_mute.is_muted() {
        return None;
    }
    let mute_app = app.clone();
    let list_app = app.clone();
    let open_app = app.clone();
    let admit_app = app.clone();
    Some(
        call_banner("call-lobby-banner", theme::amber(), dark_text())
            .child(banner_text(lobby_text(guests.len())))
            .child(
                banner_buttons()
                    .child(
                        Popover::new("call-lobby-popover")
                            .accessibility_label(tr("calls.organizer.lobby_title"))
                            .anchor(Anchor::TopLeft)
                            .offset(px(8.))
                            .open(list_open)
                            .on_open_change(move |open, _, cx| {
                                open_app
                                    .update(cx, |state, cx| state.set_call_lobby_list(*open, cx))
                            })
                            .trigger(
                                Button::new("call-lobby-view")
                                    .accessibility_label(joined([
                                        tr("calls.organizer.lobby_view"),
                                        lobby_text(guests.len()),
                                    ]))
                                    .ghost()
                                    .p_0()
                                    .h(px(PILL_HEIGHT))
                                    .rounded_full()
                                    .child(pill_face(
                                        "call-lobby-view-face",
                                        tr("calls.organizer.lobby_view").into(),
                                        false,
                                    )),
                            )
                            .content(move |_, _, _| lobby_list(&list_app, &guests)),
                    )
                    .child(
                        pill(
                            "call-lobby-admit-all",
                            tr("calls.organizer.admit_all"),
                            true,
                        )
                        .on_press(move |_, window, cx| {
                            confirm_meeting_action(&admit_app, MeetingAction::AdmitAll, window, cx)
                        }),
                    )
                    .child(
                        pill("call-lobby-mute", tr("calls.organizer.lobby_mute"), false)
                            .debug_selector(|| LOBBY_MUTE_TAG.into())
                            .on_press(move |_, _, cx| {
                                mute_app.update(cx, |state, cx| state.mute_call_lobby(true, cx))
                            }),
                    ),
            )
            .into_any_element(),
    )
}

fn confirm_remove(
    app: &Entity<AppState>,
    mri: &str,
    name: &str,
    window: &mut Window,
    cx: &mut App,
) {
    let app = app.clone();
    let mri = mri.to_owned();
    let heading = tr_with(
        "calls.organizer.remove_title",
        &[("name", &truncated(name, NAME_LIMIT))],
    );
    window.open_alert_dialog(cx, move |alert, _, _| {
        let app = app.clone();
        let mri = mri.clone();
        let cancel = Button::new("remove-cancel")
            .label(tr("common.cancel"))
            .on_click(|_, window, cx| window.close_dialog(cx));
        let remove = Button::new("remove-confirm")
            .label(tr("common.remove"))
            .danger()
            .on_click(move |_, window, cx| {
                app.update(cx, |state, cx| {
                    state.remove_call_participant(mri.clone(), cx)
                });
                window.close_dialog(cx);
            });
        alert
            .title(heading.clone())
            .description(tr("calls.organizer.remove_detail"))
            .footer(DialogFooter::new().child(cancel).child(remove))
            .on_ok(|_, _, _| false)
    });
}

fn own_tile_items(popup: PopupMenu, app: &Entity<AppState>, model: &CallModel) -> PopupMenu {
    let hide_app = app.clone();
    let mut popup = popup.min_w(px(MENU_WIDTH));
    if model.can_rename_self() {
        popup = popup.item(rename_item(app));
    }
    popup.item(
        PopupMenuItem::new(tr("calls.organizer.hide_for_me"))
            .icon(IconName::EyeOff)
            .on_click(move |_, _, cx| {
                hide_app.update(cx, |state, cx| state.set_call_hide_me(true, cx))
            }),
    )
}

pub fn tile_menu(
    popup: PopupMenu,
    app: &Entity<AppState>,
    model: &CallModel,
    mri: &str,
    name: &str,
    own: bool,
) -> PopupMenu {
    if own {
        return own_tile_items(popup, app, model);
    }
    let pinned = model.is_pinned(mri);
    let spotlighted = model.is_spotlighted(mri);
    let organizes = model.organizes_meeting();
    let raised = model
        .tiles
        .iter()
        .any(|tile| tile.mri == mri && tile.hand.is_some());
    let muted = model.tiles.iter().any(|tile| tile.mri == mri && tile.muted);
    let mut popup = popup.min_w(px(MENU_WIDTH));
    let pin_app = app.clone();
    let pin_mri = mri.to_owned();
    popup = popup.item(
        PopupMenuItem::new(if pinned {
            tr("calls.organizer.unpin")
        } else {
            tr("calls.organizer.pin_for_me")
        })
        .icon(IconName::Frame)
        .on_click(move |_, _, cx| {
            pin_app.update(cx, |state, cx| state.toggle_call_pin(&pin_mri, cx))
        }),
    );
    if model.is_one_to_one()
        || model
            .tiles
            .iter()
            .any(|tile| tile.mri == mri && tile.has_video)
    {
        let (fit_app, fit_mri) = (app.clone(), mri.to_owned());
        let fitted = model.is_fitted(mri);
        popup = popup.item(
            PopupMenuItem::new(if fitted {
                tr("calls.organizer.fill_frame")
            } else {
                tr("calls.organizer.fit_frame")
            })
            .icon(if fitted {
                IconName::Expand
            } else {
                IconName::Shrink
            })
            .on_click(move |_, _, cx| {
                fit_app.update(cx, |state, cx| state.toggle_call_fit(&fit_mri, cx))
            }),
        );
    }
    if organizes {
        let (spotlight_app, spotlight_mri) = (app.clone(), mri.to_owned());
        popup = popup.item(
            PopupMenuItem::new(if spotlighted {
                tr("calls.organizer.stop_spotlight")
            } else {
                tr("calls.organizer.spotlight_all")
            })
            .icon(IconName::Star)
            .on_click(move |_, window, cx| {
                if !spotlighted {
                    let action = MeetingAction::Spotlight(spotlight_mri.clone());
                    return confirm_meeting_action(&spotlight_app, action, window, cx);
                }
                spotlight_app.update(cx, |state, cx| {
                    state.toggle_call_spotlight(spotlight_mri.clone(), cx)
                })
            }),
        );
    }
    if organizes {
        let (mute_app, mute_mri) = (app.clone(), mri.to_owned());
        popup = popup.item(
            PopupMenuItem::new(tr("calls.organizer.mute"))
                .icon(IconName::MicOff)
                .disabled(muted)
                .on_click(move |_, _, cx| {
                    mute_app.update(cx, |state, cx| {
                        state.mute_call_participant(mute_mri.clone(), cx)
                    })
                }),
        );
    }
    if model.can_change_roles(mri) {
        popup = restriction_items(popup, app, model, mri);
    }
    if organizes && raised {
        let (hand_app, hand_mri) = (app.clone(), mri.to_owned());
        popup = popup.item(PopupMenuItem::new(tr("calls.chrome.lower_hand")).on_click(
            move |_, _, cx| {
                hand_app.update(cx, |state, cx| state.lower_call_hand(hand_mri.clone(), cx))
            },
        ));
    }
    if organizes {
        let (remove_app, remove_mri, remove_name) = (app.clone(), mri.to_owned(), name.to_owned());
        popup = popup.separator().item(
            PopupMenuItem::new(tr("calls.organizer.remove_from_meeting"))
                .icon(IconName::Close)
                .on_click(move |_, window, cx| {
                    confirm_remove(&remove_app, &remove_mri, &remove_name, window, cx)
                }),
        );
    }
    popup
}

fn modality_item(
    app: &Entity<AppState>,
    mri: &str,
    modality: Modality,
    allowed: bool,
) -> PopupMenuItem {
    let (app, mri) = (app.clone(), mri.to_owned());
    let (label, glyph) = match (modality, allowed) {
        (Modality::Mic, true) => (tr("calls.organizer.disable_mic"), IconName::MicOff),
        (Modality::Mic, false) => (tr("calls.organizer.allow_mic"), IconName::Mic),
        (Modality::Camera, true) => (tr("calls.organizer.disable_camera"), IconName::VideoOff),
        (Modality::Camera, false) => (tr("calls.organizer.allow_camera"), IconName::Video),
    };
    PopupMenuItem::new(label)
        .icon(glyph)
        .on_click(move |_, _, cx| {
            app.update(cx, |state, cx| {
                state.set_call_attendee_modality(mri.clone(), modality, !allowed, cx)
            })
        })
}

fn restriction_items(
    popup: PopupMenu,
    app: &Entity<AppState>,
    model: &CallModel,
    mri: &str,
) -> PopupMenu {
    let presenter = model.tile_role(mri) == Some(MeetingRole::Presenter);
    let (role_app, role_mri) = (app.clone(), mri.to_owned());
    popup
        .item(modality_item(
            app,
            mri,
            Modality::Mic,
            model.attendee_allowed(mri, Modality::Mic),
        ))
        .item(modality_item(
            app,
            mri,
            Modality::Camera,
            model.attendee_allowed(mri, Modality::Camera),
        ))
        .item(
            PopupMenuItem::new(if presenter {
                tr("calls.organizer.make_attendee")
            } else {
                tr("calls.organizer.make_presenter")
            })
            .icon(IconName::Users)
            .on_click(move |_, window, cx| {
                let role = if presenter {
                    MeetingRole::Attendee
                } else {
                    MeetingRole::Presenter
                };
                let action = MeetingAction::Role(role_mri.clone(), role);
                confirm_meeting_action(&role_app, action, window, cx);
            }),
        )
}

fn more_overlay(
    app: &Entity<AppState>,
    mri: &str,
    name: &str,
    own: bool,
    beside_mute_badge: bool,
    group: SharedString,
) -> Div {
    let more_label = more_for(name);
    let (app, mri_owned, name) = (app.clone(), mri.to_owned(), name.to_owned());
    let (top, right) = if beside_mute_badge {
        (
            MUTE_BADGE_INSET - (MORE_SIZE - MUTE_BADGE_SIZE) / 2.,
            MUTE_BADGE_INSET + MUTE_BADGE_SIZE + MORE_GAP,
        )
    } else {
        (MORE_INSET, MORE_INSET)
    };
    div()
        .absolute()
        .top(px(top))
        .right(px(right))
        .opacity(0.)
        .group_hover(group, |more| more.opacity(1.))
        .child(
            Button::new(SharedString::from(format!("call-tile-more-{mri}")))
                .icon(IconName::Ellipsis)
                .ghost()
                .xsmall()
                .size(px(MORE_SIZE))
                .rounded_full()
                // Theme colours: a dark chip looked out of place on light-mode tiles.
                .toast_surface()
                .text_color(theme::text())
                .accessibility_label(more_label)
                .tooltip(tr("calls.organizer.more"))
                .dropdown_menu_with_anchor(Anchor::TopRight, move |popup, _, cx| {
                    let state = app.read(cx);
                    let Some(call) = state.call.as_ref() else {
                        return popup;
                    };
                    tile_menu(popup, &app, &call.model, &mri_owned, &name, own)
                }),
        )
}

/// Adds the right-click menu and a "..." button that shows while the pointer is over the tile.
pub fn attach_tile_menu(
    tile: Stateful<Div>,
    app: &Entity<AppState>,
    mri: &str,
    name: &str,
    own: bool,
    beside_mute_badge: bool,
) -> AnyElement {
    let group = SharedString::from(format!("call-tile-group-{mri}"));
    let (context_app, context_mri, context_name) = (app.clone(), mri.to_owned(), name.to_owned());
    tile.group(group.clone())
        .relative()
        .child(more_overlay(app, mri, name, own, beside_mute_badge, group))
        .context_menu(move |popup, _, cx| {
            let state = context_app.read(cx);
            let Some(call) = state.call.as_ref() else {
                return popup;
            };
            tile_menu(
                popup,
                &context_app,
                &call.model,
                &context_mri,
                &context_name,
                own,
            )
        })
        .into_any_element()
}

/// What a tile says about a person. The hand, spotlight and pin badges in it speak for themselves.
pub(super) fn tile_words(name: &str, caption: Option<&str>, muted: bool) -> String {
    let muted = muted.then(|| tr("calls.people.muted"));
    joined([
        name.to_owned(),
        caption.unwrap_or_default().to_owned(),
        muted.unwrap_or_default(),
    ])
}

pub fn with_tile_menu(
    app: &Entity<AppState>,
    mri: &str,
    name: &str,
    own: bool,
    beside_mute_badge: bool,
    tile: AnyElement,
) -> AnyElement {
    let wrapper = div()
        .id(SharedString::from(format!("call-tile-{mri}")))
        .flex_none()
        .child(tile);
    attach_tile_menu(wrapper, app, mri, name, own, beside_mute_badge)
}

pub fn more_button(
    app: &Entity<AppState>,
    model: &CallModel,
    folded: &FoldedControls,
    fullscreen: bool,
) -> Option<AnyElement> {
    if !matches!(
        model.kind,
        crate::call::CallKind::Meeting
            | crate::call::CallKind::Direct
            | crate::call::CallKind::Group
    ) {
        return None;
    }
    let app = app.clone();
    let folded = folded.clone();
    let unread = folded.chat_unread;
    let chat_folded = folded.folds(Foldable::Chat);
    Some(
        tool_trigger(
            "call-more",
            if chat_folded && unread > 0 {
                more_for(&chat_words(unread))
            } else {
                tr("calls.organizer.more")
            },
            tool_face(
                "call-more-face",
                IconName::Ellipsis,
                tr("calls.organizer.more"),
                false,
            )
            .relative()
            .when(chat_folded && unread > 0, |face| {
                face.child(corner_badge(Corner::TopRight, 4.).child(count_badge(unread, false)))
            }),
        )
        .dropdown_menu_with_anchor(Anchor::TopRight, move |popup, window, cx| {
            let Some(model) = app.read(cx).call.as_ref().map(|call| call.model.clone()) else {
                return popup;
            };
            let max_height = super::call_view::header_menu_max_height(
                f32::from(window.viewport_size().height),
                fullscreen,
            );
            let popup = popup.max_h(px(max_height)).scrollable(true);
            more_menu(popup, window, cx, &app, &model, &folded)
        })
        .into_any_element(),
    )
}

fn more_menu(
    popup: PopupMenu,
    window: &mut Window,
    cx: &mut Context<PopupMenu>,
    app: &Entity<AppState>,
    model: &CallModel,
    folded: &FoldedControls,
) -> PopupMenu {
    let popup = folded_items(popup.min_w(px(MENU_WIDTH)), window, cx, app, model, folded);
    let popup = match model.kind {
        crate::call::CallKind::Meeting => meeting_items(popup, window, cx, app, model),
        crate::call::CallKind::Direct => one_to_one_items(popup, window, cx, app, model),
        _ => {
            let popup = record_items(popup, window, cx, app, model);
            call_caption_items(popup, app, model)
        }
    };
    let popup = merge_item(popup, app, cx);
    incoming_video_item(popup, app, model)
}

fn captions_item(popup: PopupMenu, app: &Entity<AppState>, model: &CallModel) -> PopupMenu {
    let captions_on = model.captions_on();
    if !captions_on && !model.captions_allowed() {
        return popup;
    }
    let app = app.clone();
    popup.item(
        PopupMenuItem::new(if captions_on {
            tr("calls.organizer.captions_off")
        } else {
            tr("calls.organizer.captions_on")
        })
        .icon(if captions_on {
            IconName::CaptionsOff
        } else {
            IconName::Captions
        })
        .on_click(move |_, _, cx| app.update(cx, |state, cx| state.toggle_call_captions(cx))),
    )
}

fn call_caption_items(popup: PopupMenu, app: &Entity<AppState>, model: &CallModel) -> PopupMenu {
    transcript_and_settings_items(captions_item(popup, app, model), app, model)
}

fn merge_item(popup: PopupMenu, app: &Entity<AppState>, cx: &App) -> PopupMenu {
    let state = app.read(cx);
    let merging = state.merging_calls();
    let ready = state.can_merge_calls();
    if !merging && !ready {
        return popup;
    }
    let app = app.clone();
    popup.item(
        PopupMenuItem::new(if merging {
            tr("calls.organizer.merging_calls")
        } else {
            tr("calls.organizer.merge_calls")
        })
        .icon(IconName::Users)
        .disabled(!ready)
        .on_click(move |_, _, cx| app.update(cx, |state, cx| state.merge_calls(cx))),
    )
}

fn incoming_video_item(popup: PopupMenu, app: &Entity<AppState>, model: &CallModel) -> PopupMenu {
    if model.health.incoming_video {
        return popup;
    }
    let app = app.clone();
    popup.item(
        PopupMenuItem::new(tr("calls.organizer.turn_on_incoming_video"))
            .icon(IconName::Video)
            .on_click(move |_, _, cx| {
                app.update(cx, |state, cx| state.set_call_incoming_video(true, cx))
            }),
    )
}

fn one_to_one_items(
    mut popup: PopupMenu,
    window: &mut Window,
    cx: &mut Context<PopupMenu>,
    app: &Entity<AppState>,
    model: &CallModel,
) -> PopupMenu {
    let (hold_app, transfer_app) = (app.clone(), app.clone());
    let held = model.hold == HoldState::Local;
    popup = popup.item(
        PopupMenuItem::new(if held {
            tr("common.resume")
        } else {
            tr("calls.organizer.hold")
        })
        .icon(IconName::Timer)
        .disabled(!held && !model.can_hold())
        .on_click(move |_, _, cx| hold_app.update(cx, |state, cx| state.toggle_call_hold(cx))),
    );
    popup = record_items(popup, window, cx, app, model);
    popup = call_caption_items(popup, app, model);
    let can_transfer = model.can_transfer();
    popup.item(
        PopupMenuItem::new(tr("calls.organizer.transfer_menu"))
            .icon(IconName::Forward)
            .disabled(!can_transfer)
            .on_click(move |_, window, cx| open_transfer_picker(&transfer_app, window, cx)),
    )
}

fn meeting_items(
    mut popup: PopupMenu,
    window: &mut Window,
    cx: &mut Context<PopupMenu>,
    app: &Entity<AppState>,
    model: &CallModel,
) -> PopupMenu {
    let (mute_app, board_app, info_app) = (app.clone(), app.clone(), app.clone());
    popup = popup.item(
        PopupMenuItem::new(tr("calls.meeting_info.menu"))
            .icon(IconName::Info)
            .on_click(move |_, _, cx| {
                info_app.update(cx, |state, cx| state.toggle_call_meeting_info(cx))
            }),
    );
    if model.organizes_meeting() {
        popup = popup.item(
            PopupMenuItem::new(tr("calls.people.mute_all"))
                .icon(IconName::MicOff)
                .on_click(move |_, window, cx| {
                    confirm_meeting_action(&mute_app, MeetingAction::MuteAll, window, cx)
                }),
        );
    }
    popup = record_items(popup, window, cx, app, model);
    popup = facilitator_item(popup, app, model, cx);
    if model.can_open_whiteboard() && !app.read(cx).can_share_board() {
        popup = popup.item(
            PopupMenuItem::new(tr("calls.organizer.whiteboard"))
                .icon(IconName::Frame)
                .on_click(move |_, _, cx| {
                    board_app.update(cx, |state, cx| state.open_call_whiteboard(cx))
                }),
        );
    }
    if model.can_edit_meeting_timer() {
        let timer_app = app.clone();
        popup = popup.item(
            PopupMenuItem::new(tr("calls.timer.menu_item"))
                .icon(IconName::Timer)
                .on_click(move |_, _, cx| {
                    timer_app.update(cx, |state, cx| state.set_meeting_timer_setup(true, cx))
                }),
        );
    }
    if model.interpretation.is_offered() {
        let listen_app = app.clone();
        popup = popup.item(
            PopupMenuItem::new(tr("calls.interpretation.title"))
                .icon(IconName::Languages)
                .on_click(move |_, window, cx| open_interpretation_dialog(&listen_app, window, cx)),
        );
    }
    let popup = captions_item(popup, app, model);
    let muted = app.read(cx).call_notifications_muted();
    let notifications_app = app.clone();
    let popup = popup.item(
        PopupMenuItem::new(if muted {
            tr("calls.organizer.allow_notifications")
        } else {
            tr("calls.organizer.mute_notifications")
        })
        .icon(if muted {
            IconName::Bell
        } else {
            IconName::BellOff
        })
        .on_click(move |_, _, cx| {
            notifications_app.update(cx, |state, cx| state.toggle_call_notifications(cx))
        }),
    );
    transcript_and_settings_items(popup, app, model)
}

fn facilitator_item(
    popup: PopupMenu,
    app: &Entity<AppState>,
    model: &CallModel,
    cx: &App,
) -> PopupMenu {
    if !app.read(cx).copilot_available() || !model.can_toggle_facilitator() {
        return popup;
    }
    let Some(on) = model.facilitator else {
        return popup;
    };
    let transcribing = model.transcribing;
    let can_start = on
        || transcribing
        || model.action_allowed(crate::call::RecordAction::Start(
            calling::RecordingKind::TranscriptOnly,
        ));
    let app = app.clone();
    let label = if on {
        tr("calls.facilitator.turn_off")
    } else {
        tr("calls.facilitator.turn_on")
    };
    popup.item(
        PopupMenuItem::new(label)
            .icon(IconName::Bot)
            .disabled(!can_start)
            .on_click(move |_, window, cx| {
                if on {
                    app.update(cx, |state, cx| state.set_call_facilitator(false, None, cx));
                } else if transcribing {
                    app.update(cx, |state, cx| state.set_call_facilitator(true, None, cx));
                } else {
                    super::spoken_language::open_facilitator_start_dialog(&app, window, cx);
                }
            }),
    )
}

pub fn camera_menu_button(
    app: &Entity<AppState>,
    model: &CallModel,
    backgrounds: CameraMenu,
    fullscreen: bool,
) -> Option<AnyElement> {
    if !model.can_use_camera() {
        return None;
    }
    let app = app.clone();
    Some(
        split_chevron(
            "call-camera-menu",
            "call-camera-menu-face",
            &tr("calls.chrome.camera"),
        )
        .dropdown_menu_with_anchor(Anchor::TopRight, move |popup, window, cx| {
            let state = app.read(cx);
            let Some(call) = state.call.as_ref() else {
                return popup;
            };
            let max_height = super::call_view::header_menu_max_height(
                f32::from(window.viewport_size().height),
                fullscreen,
            );
            camera_menu(popup, &app, &call.model, &backgrounds, max_height)
        })
        .into_any_element(),
    )
}

fn camera_menu(
    popup: PopupMenu,
    app: &Entity<AppState>,
    model: &CallModel,
    backgrounds: &CameraMenu,
    max_height: f32,
) -> PopupMenu {
    let camera_app = app.clone();
    let cameras = super::call_view::device_items(
        calling::camera_entries(&model.cameras),
        &model.camera_in_use(),
        move |choice, cx| {
            camera_app.update(cx, |state, cx| state.select_call_camera(choice, cx));
        },
    );
    let mut popup = popup
        .min_w(px(MENU_WIDTH))
        .max_h(px(max_height))
        .scrollable(true)
        .item(PopupMenuItem::label(tr("calls.chrome.camera")));
    for item in cameras {
        popup = popup.item(item);
    }
    background_items(
        effect_items(
            super::call_extras::quality_items(popup, app, backgrounds),
            app,
        ),
        app,
        backgrounds,
    )
}

pub fn captions_overlay(
    model: &CallModel,
    filter_profanity: bool,
    now: Instant,
) -> Option<AnyElement> {
    let lines = model.visible_captions(now);
    if lines.is_empty() {
        return None;
    }
    let height = model.view.caption_height;
    let colors = model.view.caption_colors;
    let (text, background) = (colors.text(), colors.background());
    Some(
        div()
            .id("call-captions")
            .absolute()
            .left_0()
            .right_0()
            .top(px(CAPTION_TOP))
            .bottom(px(CAPTION_BOTTOM))
            .flex()
            .map(|overlay| match model.view.caption_position {
                CaptionPosition::Bottom => overlay.items_end(),
                CaptionPosition::Top => overlay.items_start(),
            })
            .justify_center()
            .px(px(24.))
            .child(
                v_flex()
                    .w(px(CAPTION_WIDTH))
                    .max_w_full()
                    // On a small stage the oldest lines are cut off, not the newest.
                    .max_h_full()
                    .overflow_hidden()
                    .justify_end()
                    .debug_selector(|| "call-captions-box".into())
                    .gap(px(4.))
                    .px(px(16.))
                    .py(px(8.))
                    .rounded(px(10.))
                    .bg(Hsla::from(rgb(background.rgb())).opacity(background.box_opacity()))
                    .text_color(rgb(text.rgb()))
                    .text_size(px(model.view.caption_size.text_size()))
                    .children(lines.into_iter().map(|line| {
                        let age = now.saturating_duration_since(line.at).as_secs_f32();
                        let shown = line.shown(height).as_secs_f32();
                        let fade = ((shown - age) / CAPTION_FADE_SECONDS).clamp(0., 1.);
                        let words = line.words(filter_profanity).to_owned();
                        h_flex()
                            .id(("caption", line.row))
                            .debug_selector(|| format!("call-caption-{}", line.row))
                            .flex_none()
                            .text_reading(joined([line.speaker.clone(), words.clone()]))
                            .opacity(fade)
                            .gap(px(8.))
                            .items_start()
                            .child(
                                div()
                                    .flex_none()
                                    .font_weight(FontWeight::BOLD)
                                    .child(format!("{}:", line.speaker)),
                            )
                            .child(div().flex_1().min_w_0().child(words))
                    })),
            )
            .into_any_element(),
    )
}

fn focus_chip(label: String, glyph: IconName, background: Hsla, foreground: Hsla) -> Stateful<Div> {
    h_flex()
        .id(label.clone())
        .role(Role::Image)
        .aria_label(label.clone())
        .h(px(CHIP_HEIGHT))
        .px(px(8.))
        .gap(px(4.))
        .items_center()
        .rounded_full()
        .bg(background)
        .text_color(foreground)
        .text_size(theme::text_small())
        .font_weight(FontWeight::SEMIBOLD)
        .child(icon(glyph, 13., foreground))
        .child(label)
}

pub fn spotlight_chip() -> Stateful<Div> {
    focus_chip(
        tr("calls.organizer.spotlight"),
        IconName::Star,
        theme::amber(),
        dark_text(),
    )
}

pub fn pin_chip() -> Stateful<Div> {
    focus_chip(
        tr("sidebar.pinned"),
        IconName::Frame,
        hsla(0., 0., 0., 0.6),
        theme::white(),
    )
    .debug_selector(|| PIN_CHIP.into())
}

pub fn render_focus_stage(
    app: &Entity<AppState>,
    state: &AppState,
    focus: &Focus,
    size: (f32, f32),
    now: Instant,
) -> Option<AnyElement> {
    let call = state.call.as_ref()?;
    let model = &call.model;
    let me = state.directory.me.as_ref();
    let (name, renamed, user_id, speaking, muted, key, caption, hand) = if focus.own {
        (
            own_name(model, NAME_LIMIT),
            model.own_renamed.is_some(),
            me.map(|person| person.user_id.clone()),
            model.local_speaking,
            model.muted,
            VideoKey::LocalCamera,
            None,
            RaisedHand::own(model),
        )
    } else {
        let tile = model.tiles.iter().find(|tile| tile.mri == focus.mri)?;
        (
            tile.name.clone(),
            tile.renamed,
            tile.user_id.clone(),
            model.tile_speaking(tile),
            tile.muted,
            VideoKey::Person(tile.mri.clone()),
            model.tile_caption(tile),
            RaisedHand::of(model, tile),
        )
    };
    let image: Option<Arc<RenderImage>> =
        call.pictures.live(&key, now).filter(|_| caption.is_none());
    let avatar_only = image.is_none();
    let spoken = tile_words(&spoken_name(&name, renamed), caption, muted);
    let (picture_size, picture) = match image {
        Some(image) => {
            let pixels = image.size(0);
            let (width, height) =
                contain_size(size, (pixels.width.0 as f32, pixels.height.0 as f32));
            let picture = img(ImageSource::Render(image))
                .size_full()
                .object_fit(ObjectFit::Fill)
                .rounded(px(FOCUS_RADIUS))
                .into_any_element();
            ((width, height), picture)
        }
        None => (
            contain_size(size, (16., 9.)),
            v_flex()
                .size_full()
                .items_center()
                .justify_center()
                .gap(px(8.))
                .child(person_avatar(
                    &state.directory,
                    user_id.as_deref(),
                    &name,
                    FOCUS_AVATAR,
                ))
                .children(caption.map(|text| div().text_color(theme::white()).child(text)))
                .into_any_element(),
        ),
    };
    let stage = div()
        .id("call-focus-stage")
        .group_named(spoken)
        .relative()
        .w(px(picture_size.0))
        .h(px(picture_size.1))
        .flex_none()
        .overflow_hidden()
        .rounded(px(FOCUS_RADIUS))
        .when(avatar_only, |stage| stage.bg(hsla(0., 0., 0.04, 1.)))
        .border(px(FOCUS_BORDER))
        .border_color(if speaking {
            theme::green()
        } else {
            transparent_black()
        })
        .child(picture)
        .children(
            hand.as_ref()
                .map(|_| hand_outline(FOCUS_RADIUS - FOCUS_BORDER)),
        )
        .child(
            // An upright picture is narrow: what does not fit beside the hand goes below it.
            h_flex()
                .absolute()
                .top(px(12.))
                .left(px(12.))
                .right(px(12.))
                .flex_wrap()
                .gap(px(6.))
                .items_center()
                .children(hand.map(|hand| hand_badge(&hand, false)))
                .when(focus.spotlight, |chips| chips.child(spotlight_chip()))
                .when(focus.pinned, |chips| chips.child(pin_chip())),
        )
        .child(
            h_flex()
                .absolute()
                .left(px(8.))
                .bottom(px(8.))
                .gap(px(8.))
                .px(px(8.))
                .py(px(4.))
                .rounded(px(6.))
                .bg(hsla(0., 0., 0., 0.6))
                .text_color(theme::white())
                .text_size(theme::text_label())
                .font_weight(FontWeight::SEMIBOLD)
                .child(name.clone())
                .when(renamed, |plate| {
                    plate.child(edited_mark(theme::white().opacity(0.7)))
                })
                .when(muted, |plate| {
                    plate.child(icon(IconName::MicOff, 14., theme::red()))
                }),
        );
    // The stage shows the mute state in its name plate, not in the corner.
    let stage = attach_tile_menu(stage, app, &focus.mri, &name, focus.own, false);
    Some(
        div()
            .w(px(size.0))
            .h(px(size.1))
            .flex_none()
            .flex()
            .items_center()
            .justify_center()
            .child(stage)
            .into_any_element(),
    )
}

pub fn captions_state_hint(model: &CallModel) -> Option<String> {
    match model.captions {
        CaptionState::Starting => Some(tr("calls.organizer.captions_starting")),
        CaptionState::Failed(_) => Some(tr("calls.organizer.captions_failed")),
        CaptionState::On | CaptionState::Off => None,
    }
}

pub fn captions_hint_chip(model: &CallModel) -> Option<AnyElement> {
    let text = captions_state_hint(model)?;
    Some(
        div()
            .id("call-captions-hint")
            .absolute()
            .left_0()
            .right_0()
            .bottom(px(CAPTION_BOTTOM))
            .flex()
            .justify_center()
            .child(
                div()
                    .id("text")
                    .text_reading(text.clone())
                    .px(px(12.))
                    .py(px(6.))
                    .rounded_full()
                    .bg(hsla(0., 0., 0., CAPTION_BACKGROUND))
                    .text_color(theme::white())
                    .text_size(theme::text_label())
                    .child(text),
            )
            .into_any_element(),
    )
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::time::Instant;

    use gpui_kit::{
        AppContext as _, Context, Entity, IntoElement, ParentElement as _, Render, TestAppContext,
        Window, div, px,
    };
    use store::Store;

    use super::{Focus, PIN_CHIP, render_focus_stage};
    use crate::app_state::{AppState, Mode};
    use crate::call::Tile;
    use crate::views::hand_badge::{HAND_BADGE, HAND_OUTLINE};

    struct Enlarged {
        app: Entity<AppState>,
        own: bool,
        size: (f32, f32),
    }

    impl Render for Enlarged {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let focus = Focus {
                mri: "8:orgid:ada".to_owned(),
                own: self.own,
                spotlight: true,
                pinned: true,
            };
            let state = self.app.read(cx);
            let now = Instant::now();
            div().children(render_focus_stage(&self.app, state, &focus, self.size, now))
        }
    }

    /// Ada and the own person, one of them enlarged, with a raised hand of this rank.
    fn call_with_hand(hand: Option<u64>, own: bool, cx: &mut TestAppContext) -> Entity<AppState> {
        let store = Arc::new(Store::open_in_memory().unwrap());
        let mode = Mode {
            demo: true,
            ..Default::default()
        };
        let app = cx.new(|_| AppState::new(store, mode));
        app.update(cx, |state, cx| {
            state.start_test_call(cx);
            let model = &mut state.call.as_mut().unwrap().model;
            let mut ada = Tile::invited("8:orgid:ada", "Ada");
            ada.hand = hand.filter(|_| !own);
            model.tiles = vec![ada];
            model.own_hand = hand.filter(|_| own);
        });
        app
    }

    #[gpui_kit::test]
    fn the_enlarged_person_shows_a_raised_hand(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        // The test call answers from its own network thread.
        cx.executor().allow_parking();
        let size = (640., 360.);
        for own in [true, false] {
            for hand in [Some(3), None] {
                let app = call_with_hand(hand, own, cx);
                let (_, cx) = cx.add_window_view(|_, _| Enlarged { app, own, size });
                cx.update(|window, cx| window.draw(cx).clear(cx));
                for part in [HAND_BADGE, HAND_OUTLINE] {
                    let shown = cx.debug_bounds(part).is_some();
                    assert_eq!(shown, hand.is_some(), "{part}, own {own}, {hand:?}");
                }
            }
        }
    }

    /// Hand, spotlight and pin beside each other are wider than an upright video.
    #[gpui_kit::test]
    fn a_narrow_enlarged_person_keeps_every_badge(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        cx.executor().allow_parking();
        for size in [(140., 250.), (200., 356.), (640., 360.)] {
            let app = call_with_hand(Some(3), false, cx);
            let own = false;
            let (_, cx) = cx.add_window_view(|_, _| Enlarged { app, own, size });
            cx.update(|window, cx| window.draw(cx).clear(cx));
            let pin = cx.debug_bounds(PIN_CHIP).unwrap();
            assert!(pin.right() < px(size.0), "{size:?}: {pin:?}");
        }
    }
}
