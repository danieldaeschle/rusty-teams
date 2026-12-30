use crate::i18n::{tr, tr_args, tr_with};

use app_ui_kit::spoken::{SpokenControl as _, joined, read_text};
use calling::{CameraEffects, HoldState};
use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::dialog::DialogFooter;
use gpui_kit::component::menu::{PopupMenu, PopupMenuItem};
use gpui_kit::component::{Disableable as _, WindowExt as _, h_flex, v_flex};
use gpui_kit::*;

use super::call_banner::{banner_buttons, banner_text, call_banner};
use super::call_organizer::pill;
use super::call_view_menu::switch_item;
use super::camera_menu::CameraMenu;
use super::transfer_picker::{PickerMode, TransferPicker};
use super::widgets::icon;
use crate::app_state::AppState;
use crate::call::{ActiveCall, CallModel, RecordAction, RecordingChip};
use crate::theme::{self, ElevatedSurface as _};

const STAGE_RADIUS: f32 = 12.;
const BACKDROP_OPACITY: f32 = 0.55;
const CARD_WIDTH: f32 = 420.;
const HELD_TITLE_MIN_WIDTH: f32 = 100.;

fn dark_text() -> Hsla {
    hsla(0., 0., 0.08, 1.)
}

pub fn recording_chip(model: &CallModel) -> Option<AnyElement> {
    let chip = crate::call::recording_chip(
        model.recording,
        model.recording_audio_only,
        model.transcribing,
    )?;
    let color = match chip {
        RecordingChip::Transcribing => theme::accent_text(),
        RecordingChip::Recording | RecordingChip::RecordingAudio => theme::red(),
    };
    Some(
        h_flex()
            .id("call-recording")
            .text_reading(chip.label())
            .flex_none()
            .gap(px(6.))
            .items_center()
            .text_size(theme::text_label())
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(color)
            .child(div().size(px(9.)).rounded_full().bg(color))
            .child(chip.label())
            .into_any_element(),
    )
}

pub fn return_button(app: &Entity<AppState>, model: &CallModel) -> Option<AnyElement> {
    model.breakout.as_ref().filter(|room| room.main.is_some())?;
    let app = app.clone();
    Some(
        div()
            .flex_none()
            .debug_selector(|| "shell/islands/main/call-header/return-main".into())
            .child(
                Button::new("call-return-main")
                    .label(tr("calls.chrome.return_main"))
                    .on_click(move |_, _, cx| {
                        app.update(cx, |state, cx| state.return_to_main_meeting(cx))
                    }),
            )
            .into_any_element(),
    )
}

pub fn room_chip(model: &CallModel) -> Option<AnyElement> {
    model.breakout.as_ref()?;
    Some(
        div()
            .id("call-room")
            .text_reading(tr("calls.chrome.breakout_room"))
            .flex_none()
            .text_size(theme::text_label())
            .text_color(theme::text_muted())
            .child(tr("calls.chrome.breakout_room"))
            .into_any_element(),
    )
}

pub fn hold_panel(app: &Entity<AppState>, model: &CallModel) -> Option<AnyElement> {
    let (title, detail) = match model.hold {
        HoldState::Active => return None,
        HoldState::Local => (
            tr("calls.chrome.on_hold"),
            tr_with("calls.hold.local_detail", &[("name", &model.peer_name)]),
        ),
        HoldState::Remote => (
            tr("calls.chrome.you_on_hold"),
            tr_with("calls.hold.remote_detail", &[("name", &model.peer_name)]),
        ),
    };
    let resume = (model.hold == HoldState::Local).then(|| {
        let app = app.clone();
        Button::new("call-resume")
            .label(tr("common.resume"))
            .on_click(move |_, _, cx| app.update(cx, |state, cx| state.toggle_call_hold(cx)))
    });
    Some(
        v_flex()
            .id("call-hold")
            .group_named(joined([title.clone(), detail.clone()]))
            .flex_1()
            .min_h_0()
            .items_center()
            .justify_center()
            .gap(px(12.))
            .child(
                div()
                    .size(px(96.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded_full()
                    .bg(theme::surface_raised())
                    .child(icon(IconName::Clock, 48., theme::text())),
            )
            .child(
                div()
                    .text_size(px(22.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(title),
            )
            .child(
                div()
                    .text_size(theme::text_body())
                    .text_color(theme::text_muted())
                    .child(detail),
            )
            .children(resume)
            .into_any_element(),
    )
}

pub fn whiteboard_stage(app: &Entity<AppState>, model: &CallModel) -> Option<AnyElement> {
    let label = model.whiteboard_label()?;
    let glyph = if model.content_share_is_whiteboard() {
        IconName::Pencil
    } else {
        IconName::FileText
    };
    let subject = model.content_share_subject().map(|subject| {
        read_text("subject", subject.to_owned())
            .max_w_full()
            .min_w_0()
            .truncate()
            .text_center()
            .text_size(theme::text_body())
            .text_color(hsla(0., 0., 1., 0.72))
    });
    let open = model.content_share_url().is_some().then(|| {
        let app = app.clone();
        Button::new("call-whiteboard-open")
            .label(tr("calls.chrome.open_in_browser"))
            .icon(IconName::ExternalLink)
            .on_click(move |_, _, cx| app.update(cx, |state, cx| state.open_call_content_share(cx)))
    });
    Some(
        v_flex()
            .id("call-whiteboard-stage")
            .flex_1()
            .min_w_0()
            .h_full()
            .px(px(24.))
            .overflow_hidden()
            .items_center()
            .justify_center()
            .gap(px(12.))
            .rounded(px(STAGE_RADIUS))
            .bg(hsla(0., 0., 0.04, 1.))
            .text_color(theme::white())
            .child(icon(glyph, 56., theme::white()))
            .child(
                read_text("label", label)
                    .max_w_full()
                    .min_w_0()
                    .text_center()
                    .text_size(px(18.))
                    .font_weight(FontWeight::SEMIBOLD),
            )
            .children(subject)
            .children(open)
            .into_any_element(),
    )
}

pub fn held_meeting_banner(app: &Entity<AppState>, state: &AppState) -> Option<AnyElement> {
    if state
        .call
        .as_ref()
        .is_some_and(|call| call.consult.is_some())
    {
        return None;
    }
    let held = state.held_call.as_ref()?;
    let id = held.id;
    let title = &held.model.title;
    let resume = app.clone();
    let leave = app.clone();
    Some(
        call_banner("held-meeting", theme::surface_raised(), theme::text())
            .debug_selector(|| "shell/islands/main/call-banners/held-meeting".into())
            .px(px(12.))
            .gap_x(px(10.))
            .justify_start()
            .font_weight(FontWeight::NORMAL)
            .child(icon(IconName::Clock, 16., theme::text_muted()))
            .child(
                read_text("held-title", title.clone())
                    .flex_1()
                    .min_w(px(HELD_TITLE_MIN_WIDTH))
                    .truncate(),
            )
            .child(
                read_text("held-state", tr("calls.chrome.on_hold"))
                    .flex_none()
                    .text_color(theme::text_muted()),
            )
            .child(
                banner_buttons()
                    .gap_x(px(10.))
                    .child(
                        Button::new("resume-meeting")
                            .label(tr("common.resume"))
                            .accessibility_label(joined([tr("common.resume"), title.clone()]))
                            .disabled(!state.can_resume_meeting(id))
                            .on_click(move |_, _, cx| {
                                resume.update(cx, |state, cx| state.resume_meeting(id, cx))
                            }),
                    )
                    .child(
                        Button::new("leave-held-meeting")
                            .label(tr("common.leave"))
                            .accessibility_label(joined([tr("common.leave"), title.clone()]))
                            .disabled(
                                held.pending_leave
                                    || state.call_switch_in_flight()
                                    || state.merging_calls(),
                            )
                            .on_click(move |_, _, cx| {
                                leave.update(cx, |state, cx| {
                                    state.leave_held_meeting(id);
                                    cx.notify();
                                })
                            }),
                    ),
            )
            .into_any_element(),
    )
}

pub fn consult_banner(app: &Entity<AppState>, state: &AppState) -> Option<AnyElement> {
    let call = state.call.as_ref()?;
    let consult = call.consult.as_ref()?;
    state.held_call.as_ref()?;
    let ready = call.ready_to_transfer();
    let merging = call.merging.is_some();
    let first_name = consult
        .held_name
        .split_whitespace()
        .next()
        .unwrap_or("call")
        .to_owned();
    let (transfer_app, resume_app) = (app.clone(), app.clone());
    let transfer = pill("call-consult-transfer", tr("calls.chrome.transfer"), true)
        .debug_selector(|| "shell/islands/main/call-banners/call-consult/transfer".into());
    let transfer = if ready {
        transfer.on_press(move |_, _, cx| {
            transfer_app.update(cx, |state, cx| state.transfer_consulted(cx))
        })
    } else {
        transfer.opacity(0.5).cursor_default().aria_disabled(true)
    };
    let resume = {
        let mut args = std::collections::HashMap::new();
        args.insert("name".to_owned(), first_name);
        pill(
            "call-consult-resume",
            tr_args("calls.chrome.resume_person", &args),
            false,
        )
    }
    .debug_selector(|| "shell/islands/main/call-banners/call-consult/resume".into());
    let resume = if merging {
        resume.opacity(0.5).cursor_default().aria_disabled(true)
    } else {
        resume
            .on_press(move |_, _, cx| resume_app.update(cx, |state, cx| state.resume_held_call(cx)))
    };
    Some(
        call_banner("call-consult-banner", theme::amber(), dark_text())
            .debug_selector(|| "shell/islands/main/call-banners/call-consult".into())
            .child(banner_text(consult.banner_text()))
            .child(banner_buttons().child(transfer).child(resume))
            .into_any_element(),
    )
}

pub fn consent_overlay(app: &Entity<AppState>, model: &CallModel) -> Option<AnyElement> {
    if !model.consent_required {
        return None;
    }
    let app = app.clone();
    let title = h_flex()
        .gap(px(8.))
        .items_center()
        .child(div().size(px(10.)).rounded_full().bg(theme::red()))
        .child(card_title(tr("calls.chrome.recording_notice")));
    let accept = Button::new("call-consent-ok")
        .label(tr("common.ok"))
        .on_click(move |_, _, cx| app.update(cx, |state, cx| state.accept_recording_notice(cx)));
    Some(call_card(
        "call-consent",
        tr("calls.chrome.recording_notice"),
        title,
        tr("calls.chrome.recording_accept_hint"),
        h_flex().child(accept),
    ))
}

/// Everybody else left the meeting: stay, or leave now or when nobody answers.
pub fn alone_overlay(app: &Entity<AppState>, call: &ActiveCall) -> Option<AnyElement> {
    let minutes = call
        .alone_minutes
        .filter(|_| !call.model.consent_required)?;
    let (stay_app, leave_app) = (app.clone(), app.clone());
    let detail = if minutes == 1 {
        tr("calls.alone.detail_one")
    } else {
        tr_with("calls.alone.detail", &[("minutes", &minutes.to_string())])
    };
    let stay = Button::new("call-alone-stay")
        .label(tr("calls.alone.stay"))
        .on_click(move |_, _, cx| {
            stay_app.update(cx, |state, cx| state.stay_alone_in_meeting(cx));
        });
    let leave = Button::new("call-alone-leave")
        .label(tr("common.leave"))
        .danger()
        .on_click(move |_, _, cx| leave_app.update(cx, |state, cx| state.leave_call(cx)));
    Some(call_card(
        "call-alone",
        tr("calls.alone.title"),
        card_title(tr("calls.alone.title")),
        detail,
        h_flex().gap(px(8.)).child(stay).child(leave),
    ))
}

fn card_title(text: String) -> Div {
    div()
        .text_size(theme::text_heading())
        .font_weight(FontWeight::SEMIBOLD)
        .child(text)
}

/// A question that covers the whole call until it is answered.
fn call_card(
    name: &'static str,
    question: String,
    title: Div,
    detail: String,
    buttons: Div,
) -> AnyElement {
    div()
        .id(name)
        .debug_selector(move || name.into())
        .absolute()
        .top_0()
        .left_0()
        .size_full()
        .flex()
        .items_center()
        .justify_center()
        .child(
            div()
                .id((name, 1usize))
                .absolute()
                .top_0()
                .left_0()
                .size_full()
                .bg(black().opacity(BACKDROP_OPACITY))
                .occlude(),
        )
        .child(
            v_flex()
                .id((name, 2usize))
                .role(Role::Dialog)
                .aria_label(question)
                .aria_description(detail.clone())
                .w(px(CARD_WIDTH))
                .max_w(relative(1.))
                .p(px(20.))
                .gap(px(12.))
                .rounded(px(10.))
                .dialog_surface()
                .text_color(theme::text())
                .occlude()
                .child(title)
                .child(
                    div()
                        .text_size(theme::text_label())
                        .text_color(theme::text_muted())
                        .child(detail),
                )
                .child(h_flex().w_full().justify_end().child(buttons)),
        )
        .into_any_element()
}

pub fn confirm_record_action(
    app: &Entity<AppState>,
    action: RecordAction,
    window: &mut Window,
    cx: &mut App,
) {
    if let RecordAction::Start(kind) = action {
        return super::spoken_language::open_start_dialog(app, kind, window, cx);
    }
    let Some(title) = action.confirm_title() else {
        return;
    };
    let app = app.clone();
    window.open_alert_dialog(cx, move |alert, _, _| {
        let app = app.clone();
        let cancel = Button::new("recording-cancel")
            .label(tr("common.cancel"))
            .on_click(|_, window, cx| window.close_dialog(cx));
        let stop = Button::new("recording-stop")
            .label(tr("common.stop"))
            .danger()
            .on_click(move |_, window, cx| {
                app.update(cx, |state, cx| state.run_call_record_action(action, cx));
                window.close_dialog(cx);
            });
        alert
            .title(title)
            .description(tr("calls.record.stop_detail"))
            .footer(DialogFooter::new().child(cancel).child(stop))
            .on_ok(|_, _, _| false)
    });
}

pub fn open_transfer_picker(app: &Entity<AppState>, window: &mut Window, cx: &mut App) {
    let candidates = app.read(cx).transfer_candidates();
    let picker_app = app.clone();
    let picker =
        cx.new(|cx| TransferPicker::new(picker_app, candidates, PickerMode::Transfer, window, cx));
    app.update(cx, |state, cx| {
        state.open_transfer_picker(picker.into(), cx)
    });
}

pub fn open_invite_picker(app: &Entity<AppState>, window: &mut Window, cx: &mut App) {
    let candidates = app.read(cx).invite_candidates();
    let picker_app = app.clone();
    let picker =
        cx.new(|cx| TransferPicker::new(picker_app, candidates, PickerMode::Invite, window, cx));
    app.update(cx, |state, cx| state.open_invite_picker(picker.into(), cx));
}

pub fn quality_items(popup: PopupMenu, app: &Entity<AppState>, menu: &CameraMenu) -> PopupMenu {
    let preview_id = menu.preview_id;
    let choices = [
        (calling::VideoQuality::Auto, "Auto"),
        (calling::VideoQuality::P720, "720p"),
        (calling::VideoQuality::P1080, "1080p"),
    ];
    let mut popup = popup
        .separator()
        .item(PopupMenuItem::label(tr("calls.chrome.video_quality")));
    for (quality, label) in choices {
        let app = app.clone();
        let menu_label = if quality == calling::VideoQuality::Auto {
            tr("calls.chrome.auto")
        } else {
            label.to_owned()
        };
        popup = popup.item(
            PopupMenuItem::new(menu_label)
                .checked(menu.quality == quality)
                .on_click(move |_, _, cx| {
                    app.update(cx, |state, cx| {
                        state.pick_camera_quality(preview_id, quality, cx)
                    })
                }),
        );
    }
    popup
}

fn effect_switch_item(
    app: &Entity<AppState>,
    id: &'static str,
    label: String,
    on: fn(&CameraEffects) -> bool,
    change: fn(&mut CameraEffects),
) -> PopupMenuItem {
    switch_item(
        id,
        label,
        app,
        move |state| on(&state.call_effects),
        move |state, cx| {
            let mut effects = state.call_effects;
            change(&mut effects);
            state.set_call_effects(effects, cx);
        },
    )
}

pub fn effect_items(popup: PopupMenu, app: &Entity<AppState>) -> PopupMenu {
    popup
        .separator()
        .item(PopupMenuItem::label(tr("calls.chrome.effects")))
        .item(effect_switch_item(
            app,
            "call-effect-mirror",
            tr("calls.chrome.mirror_video"),
            |effects| effects.mirror,
            |effects| effects.mirror = !effects.mirror,
        ))
        .item(effect_switch_item(
            app,
            "call-effect-framing",
            tr("calls.chrome.auto_framing"),
            |effects| effects.auto_framing,
            |effects| effects.auto_framing = !effects.auto_framing,
        ))
        .item(effect_switch_item(
            app,
            "call-effect-brightness",
            tr("calls.chrome.adjust_brightness"),
            |effects| effects.adjust_brightness,
            |effects| effects.adjust_brightness = !effects.adjust_brightness,
        ))
        .item(effect_switch_item(
            app,
            "call-effect-soft-focus",
            tr("calls.chrome.soft_focus"),
            |effects| effects.soft_focus,
            |effects| effects.soft_focus = !effects.soft_focus,
        ))
}
