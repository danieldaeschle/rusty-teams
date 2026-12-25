use calling::{MAX_TIMER_DURATION_MS, TimerStatus, TimerTone, format_countdown, now_epoch_ms};
use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::dialog::{Dialog, DialogFooter};
use gpui_kit::component::{Disableable as _, WindowExt as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::widgets::icon;
use crate::app_state::AppState;
use crate::call::CallModel;
use crate::i18n::tr;
use crate::theme;

const SETUP_WIDTH: f32 = 340.;
const BAR_HEIGHT: f32 = 36.;
const PROGRESS_HEIGHT: f32 = 3.;
const MINUTE_MS: i64 = 60_000;
const MIN_STEP_DURATION_MS: u64 = 60_000;

fn tone_accent(tone: TimerTone) -> Hsla {
    match tone {
        TimerTone::Normal => theme::accent_text(),
        TimerTone::Warning => theme::amber(),
        TimerTone::Overtime => theme::red(),
    }
}

/// Full-width countdown bar rendered directly below the top meeting toolbar while a timer is active.
pub fn meeting_timer_bar(app: &Entity<AppState>, model: &CallModel) -> Option<AnyElement> {
    if !model.can_use_meeting_timer() {
        return None;
    }
    let timer = model
        .meeting_timer
        .as_ref()
        .filter(|timer| timer.is_active())?;
    let now_ms = now_epoch_ms();
    let remaining_ms = timer.remaining_ms(now_ms);
    let countdown = format_countdown(remaining_ms);
    let tone = timer.tone(now_ms);
    let accent = tone_accent(tone);
    let progress = timer.progress(now_ms);
    let paused = timer.status == TimerStatus::Paused;
    let overtime = remaining_ms <= 0;
    let can_edit = model.can_edit_meeting_timer();

    let (pause_app, reset_app, cancel_app) = (app.clone(), app.clone(), app.clone());
    let status_note = if paused {
        Some(tr("calls.timer.paused"))
    } else if overtime {
        Some(tr("calls.timer.over_time"))
    } else {
        None
    };

    Some(
        v_flex()
            .id("call-meeting-timer-bar")
            .debug_selector(|| "shell/islands/main/call-banners/meeting-timer".into())
            .w_full()
            .flex_none()
            .bg(theme::surface_raised())
            .child(
                h_flex()
                    .w_full()
                    .min_w_0()
                    .min_h(px(BAR_HEIGHT))
                    .flex_wrap()
                    .px(px(16.))
                    .py(px(4.))
                    .gap_x(px(10.))
                    .gap_y(px(4.))
                    .items_center()
                    .child(icon(IconName::Timer, 16., accent))
                    .child(
                        div()
                            .flex_none()
                            .text_size(theme::text_heading())
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(accent)
                            .child(countdown),
                    )
                    .children(status_note.map(|label| {
                        div()
                            .flex_none()
                            .text_size(theme::text_small())
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(accent)
                            .child(label)
                    }))
                    .when(can_edit, |row| {
                        row.child(
                            Button::new("meeting-timer-pause-resume")
                                .ghost()
                                .label(if paused {
                                    tr("calls.timer.resume")
                                } else {
                                    tr("calls.timer.pause")
                                })
                                .on_click(move |_, _, cx| {
                                    pause_app.update(cx, |state, cx| {
                                        state.toggle_meeting_timer_pause(cx)
                                    });
                                }),
                        )
                        .child(
                            Button::new("meeting-timer-reset")
                                .ghost()
                                .icon(IconName::RotateCcw)
                                .label(tr("calls.timer.reset"))
                                .on_click(move |_, _, cx| {
                                    reset_app.update(cx, |state, cx| state.reset_meeting_timer(cx));
                                }),
                        )
                    })
                    .child(div().flex_1().min_w_0())
                    .when(can_edit, |row| {
                        row.child(
                            Button::new("meeting-timer-cancel")
                                .ghost()
                                .icon(IconName::Close)
                                .tooltip(tr("calls.timer.cancel"))
                                .on_click(move |_, _, cx| {
                                    cancel_app
                                        .update(cx, |state, cx| state.cancel_meeting_timer(cx));
                                }),
                        )
                    }),
            )
            .child(
                div()
                    .w_full()
                    .h(px(PROGRESS_HEIGHT))
                    .bg(theme::border())
                    .overflow_hidden()
                    .child(div().h_full().w(relative(progress)).bg(accent)),
            )
            .into_any_element(),
    )
}

fn quick_add_chip(
    id: &'static str,
    label: String,
    delta_ms: i64,
    disabled: bool,
    app: &Entity<AppState>,
) -> Button {
    let app = app.clone();
    Button::new(id)
        .label(label)
        .disabled(disabled)
        .on_click(move |_, window, cx| {
            app.update(cx, |state, cx| {
                state.adjust_meeting_timer_draft(delta_ms, cx)
            });
            window.refresh();
        })
}

/// Opens the Meeting Timer setup dialog matching Teams (`MM:SS` spinner, `+1/+5/+10 min`, Cancel, Start).
pub fn open_timer_setup(app: &Entity<AppState>, window: &mut Window, cx: &mut App) {
    let app = app.clone();
    window.open_dialog(cx, move |dialog: Dialog, _, cx| {
        let state = app.read(cx);
        let (draft_ms, active, can_edit) = state
            .call
            .as_ref()
            .map(|call| {
                (
                    call.timer_draft_ms,
                    call.model.meeting_timer.is_some(),
                    call.model.can_edit_meeting_timer(),
                )
            })
            .unwrap_or((calling::DEFAULT_TIMER_DURATION_MS, false, false));
        let formatted = format_countdown(draft_ms as i64);
        let at_min = draft_ms <= MIN_STEP_DURATION_MS;
        let at_max = draft_ms >= MAX_TIMER_DURATION_MS;

        let minus_app = app.clone();
        let plus_app = app.clone();
        let cancel_app = app.clone();
        let start_app = app.clone();

        dialog
            .title(tr("calls.timer.title"))
            .w(px(SETUP_WIDTH))
            .child(
                v_flex()
                    .id("meeting-timer-setup")
                    .gap(px(14.))
                    .items_center()
                    .child(
                        h_flex()
                            .w_full()
                            .justify_center()
                            .items_center()
                            .gap(px(12.))
                            .child(
                                Button::new("meeting-timer-minus-1")
                                    .icon(IconName::Minus)
                                    .disabled(at_min || !can_edit)
                                    .on_click(move |_, window, cx| {
                                        minus_app.update(cx, |state, cx| {
                                            state.adjust_meeting_timer_draft(-MINUTE_MS, cx)
                                        });
                                        window.refresh();
                                    }),
                            )
                            .child(
                                div()
                                    .min_w(px(110.))
                                    .py(px(8.))
                                    .px(px(14.))
                                    .rounded(px(8.))
                                    .bg(theme::surface_raised())
                                    .text_center()
                                    .text_size(px(28.))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(theme::text())
                                    .child(formatted),
                            )
                            .child(
                                Button::new("meeting-timer-plus-1-step")
                                    .icon(IconName::Plus)
                                    .disabled(at_max || !can_edit)
                                    .on_click(move |_, window, cx| {
                                        plus_app.update(cx, |state, cx| {
                                            state.adjust_meeting_timer_draft(MINUTE_MS, cx)
                                        });
                                        window.refresh();
                                    }),
                            ),
                    )
                    .child(
                        h_flex()
                            .gap(px(8.))
                            .justify_center()
                            .child(quick_add_chip(
                                "meeting-timer-add-1",
                                tr("calls.timer.add_1_min"),
                                MINUTE_MS,
                                at_max || !can_edit,
                                &app,
                            ))
                            .child(quick_add_chip(
                                "meeting-timer-add-5",
                                tr("calls.timer.add_5_min"),
                                5 * MINUTE_MS,
                                at_max || !can_edit,
                                &app,
                            ))
                            .child(quick_add_chip(
                                "meeting-timer-add-10",
                                tr("calls.timer.add_10_min"),
                                10 * MINUTE_MS,
                                at_max || !can_edit,
                                &app,
                            )),
                    ),
            )
            .footer(
                DialogFooter::new()
                    .child(
                        Button::new("meeting-timer-cancel-setup")
                            .label(tr("calls.timer.cancel"))
                            .disabled(!active || !can_edit)
                            .on_click(move |_, window, cx| {
                                cancel_app.update(cx, |state, cx| state.cancel_meeting_timer(cx));
                                window.close_dialog(cx);
                            }),
                    )
                    .child(
                        Button::new("meeting-timer-start")
                            .primary()
                            .label(tr("calls.timer.start"))
                            .disabled(!can_edit)
                            .on_click(move |_, window, cx| {
                                start_app.update(cx, |state, cx| state.start_meeting_timer(cx));
                                window.close_dialog(cx);
                            }),
                    ),
            )
    });
}
