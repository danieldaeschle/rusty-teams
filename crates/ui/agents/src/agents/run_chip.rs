use std::sync::Arc;

use gpui_kit::assets::IconName;
use gpui_kit::component::{h_flex, tooltip::Tooltip, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::runs::{AgentRun, AgentRuns, RunState, format_elapsed};
use super::spinner::spinner;
use super::{AgentRunsHandle, open_session, retry_run};
use crate::i18n::tr;
use crate::theme;
use crate::views::widgets::icon;

pub const RUN_CHIP_TAG: &str = "agent-run-chip";
pub const DONE_RUN_DISMISS_TAG: &str = "agent-run-chip/done/dismiss";
pub const FAILED_RUN_TAG: &str = "agent-run-chip/failed";
pub const FAILED_RUN_DISMISS_TAG: &str = "agent-run-chip/failed/dismiss";
const CHIP_HEIGHT: f32 = 28.;
const CHIP_MAX_WIDTH: f32 = 310.;
const BUTTON_HEIGHT: f32 = 24.;
const STATUS_ICON: f32 = 12.;
const STEP_TIME_WIDTH: f32 = 30.;
const STEP_MIN_WIDTH: f32 = 60.;

fn with_runs(cx: &mut App, change: impl FnOnce(&mut AgentRuns, &mut Context<AgentRuns>)) {
    cx.global::<AgentRunsHandle>().0.clone().update(cx, change);
}

fn chip_button(id: String, label: String, primary: bool) -> Stateful<Div> {
    div()
        .id(ElementId::Name(id.into()))
        .h(px(BUTTON_HEIGHT))
        .px(px(8.))
        .flex()
        .flex_none()
        .items_center()
        .rounded(px(6.))
        .cursor_pointer()
        .text_color(theme::accent_text())
        .font_weight(FontWeight::SEMIBOLD)
        .when(primary, |button| button.bg(theme::surface_raised()))
        .hover(move |button| {
            button.bg(if primary {
                theme::popup_hover()
            } else {
                theme::surface_raised()
            })
        })
        .child(label)
}

fn dismiss_button(run_id: u64) -> Stateful<Div> {
    div()
        .id(("agent-dismiss", run_id as usize))
        .size(px(BUTTON_HEIGHT))
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .rounded(px(6.))
        .cursor_pointer()
        .hover(|button| button.bg(theme::surface_raised()))
        .child(icon(IconName::X, STATUS_ICON, theme::text_faint()))
        .on_click(move |_, _, cx| {
            cx.stop_propagation();
            with_runs(cx, |runs, cx| runs.dismiss(run_id, cx));
        })
}

fn label(text: String, color: Hsla) -> Div {
    div()
        .min_w_0()
        .max_w_full()
        .truncate()
        .text_color(color)
        .child(text)
}

fn step_text(text: String) -> Div {
    div()
        .min_w(px(0.))
        .truncate()
        .text_color(theme::text_muted())
        .child(text)
}

fn elapsed_text(run: &AgentRun) -> Div {
    div()
        .flex_none()
        .text_color(theme::text_faint())
        .child(run.elapsed_text())
}

/// The buttons of a run that has ended go on in the next line where they don't fit.
/// Without a fixed width the height would count a second line for a step that is cut short.
fn wrap_buttons(row: Stateful<Div>) -> Stateful<Div> {
    row.w(px(CHIP_MAX_WIDTH))
        .h_auto()
        .py(px((CHIP_HEIGHT - BUTTON_HEIGHT) / 2.))
        .flex_wrap()
}

fn ended_step_text(text: String) -> Div {
    step_text(text).flex_1().min_w(px(STEP_MIN_WIDTH))
}

fn chip_row(run: &AgentRun, fill: Hsla) -> Stateful<Div> {
    let run_id = run.id;
    let step = run.shown_step();
    let session_id = run.session_id.clone();
    let row = h_flex()
        .id(("agent-chip", run_id as usize))
        .debug_selector(|| RUN_CHIP_TAG.into())
        .h(px(CHIP_HEIGHT))
        .max_w_full()
        .pl(px(10.))
        .pr(px(4.))
        .gap(px(8.))
        .flex_none()
        .items_center()
        .rounded(px(8.))
        .bg(fill)
        .cursor_pointer()
        .text_size(theme::text_small())
        .text_color(theme::text_soft())
        .tooltip(move |window, cx| Tooltip::new(step.clone()).build(window, cx))
        .on_click(move |_, _, cx| with_runs(cx, |runs, cx| runs.toggle_expanded(run_id, cx)));
    let action_label = run.action_label.clone();
    match &run.state {
        RunState::Running => row
            .w(px(CHIP_MAX_WIDTH))
            .child(spinner(STATUS_ICON))
            .child(label(action_label, theme::text_soft()))
            .child(step_text(run.shown_step()).flex_1())
            .child(elapsed_text(run))
            .child(
                div()
                    .size(px(BUTTON_HEIGHT))
                    .flex()
                    .flex_none()
                    .items_center()
                    .justify_center()
                    .child(icon(
                        if run.expanded {
                            IconName::ChevronUp
                        } else {
                            IconName::ChevronDown
                        },
                        STATUS_ICON,
                        theme::text_faint(),
                    )),
            ),
        RunState::Done => wrap_buttons(row)
            .child(icon(IconName::Check, STATUS_ICON, theme::accent_text()))
            .child(label(action_label, theme::text_soft()))
            .child(ended_step_text(run.shown_step()))
            .child(elapsed_text(run))
            .when(!session_id.is_empty(), |row| {
                row.child(
                    chip_button(
                        format!("agent-open-{run_id}"),
                        tr("agents.run.open_session"),
                        true,
                    )
                    .on_click(move |_, _, cx| {
                        cx.stop_propagation();
                        open_session(&session_id, cx);
                    }),
                )
            })
            .child(dismiss_button(run_id).debug_selector(|| DONE_RUN_DISMISS_TAG.into())),
        RunState::Failed { .. } => {
            wrap_buttons(row)
                .debug_selector(|| FAILED_RUN_TAG.into())
                .child(icon(IconName::X, STATUS_ICON, theme::red_soft()))
                .child(label(tr("agents.run.failed"), theme::red_tint()))
                .child(ended_step_text(run.shown_step()))
                .child(
                    chip_button(format!("agent-log-{run_id}"), tr("agents.run.log"), false)
                        .on_click(move |_, _, cx| {
                            cx.stop_propagation();
                            with_runs(cx, |runs, cx| runs.toggle_expanded(run_id, cx));
                        }),
                )
                .child(
                    chip_button(format!("agent-retry-{run_id}"), tr("common.retry"), false)
                        .on_click(move |_, _, cx| {
                            cx.stop_propagation();
                            retry_run(run_id, cx);
                        }),
                )
                .when(!session_id.is_empty(), |row| {
                    row.child(
                        chip_button(
                            format!("agent-open-{run_id}"),
                            tr("agents.run.open_session"),
                            false,
                        )
                        .on_click(move |_, _, cx| {
                            cx.stop_propagation();
                            open_session(&session_id, cx);
                        }),
                    )
                })
                .child(dismiss_button(run_id).debug_selector(|| FAILED_RUN_DISMISS_TAG.into()))
        }
        RunState::Stopped => wrap_buttons(row)
            .child(icon(IconName::Square, STATUS_ICON, theme::text_faint()))
            .child(label(action_label, theme::text_soft()))
            .child(ended_step_text(tr("agents.run.stopped")))
            .child(elapsed_text(run))
            .when(!session_id.is_empty(), |row| {
                row.child(
                    chip_button(
                        format!("agent-open-{run_id}"),
                        tr("agents.run.open_session"),
                        false,
                    )
                    .on_click(move |_, _, cx| {
                        cx.stop_propagation();
                        with_runs(cx, |runs, cx| runs.stop_and_open_session(run_id, cx));
                    }),
                )
            })
            .child(dismiss_button(run_id)),
    }
}

fn step_row(elapsed: String, text: String, current: bool) -> Div {
    h_flex()
        .gap(px(8.))
        .items_center()
        .overflow_hidden()
        .whitespace_nowrap()
        .text_color(if current {
            theme::text_strong()
        } else {
            theme::text_muted()
        })
        .child(
            div()
                .w(px(STEP_TIME_WIDTH))
                .flex_none()
                .text_right()
                .font_features(FontFeatures(Arc::new(vec![("tnum".to_owned(), 1)])))
                .text_color(theme::text_faint())
                .child(elapsed),
        )
        .child(div().min_w(px(0.)).truncate().child(text))
}

fn stop_row(run_id: u64) -> Div {
    h_flex().mt(px(2.)).items_center().justify_end().child(
        chip_button(format!("agent-stop-{run_id}"), tr("common.stop"), false).on_click(
            move |_, _, cx| {
                cx.stop_propagation();
                with_runs(cx, |runs, cx| runs.stop(run_id, cx));
            },
        ),
    )
}

fn detail_panel(run: &AgentRun, fill: Hsla) -> Div {
    let panel = v_flex()
        .w(px(CHIP_MAX_WIDTH))
        .max_w_full()
        .py(px(8.))
        .px(px(10.))
        .gap(px(6.))
        .rounded(px(8.))
        .bg(fill)
        .text_size(theme::text_small())
        .text_color(theme::text_muted());
    if matches!(run.state, RunState::Failed { .. }) {
        let lines = run.log_lines();
        if lines.is_empty() {
            return panel.child(tr("agents.run.no_output"));
        }
        return panel.children(lines.iter().map(|line| {
            div()
                .overflow_hidden()
                .whitespace_nowrap()
                .text_ellipsis()
                .child(line.clone())
        }));
    }
    let steps = run.visible_steps();
    if steps.is_empty() {
        return panel
            .child(tr("agents.run.no_steps"))
            .when(run.is_running(), |panel| panel.child(stop_row(run.id)));
    }
    let last = steps.len() - 1;
    panel
        .children(steps.iter().enumerate().map(|(index, (elapsed, text))| {
            step_row(format_elapsed(*elapsed), text.clone(), index == last)
        }))
        .when(run.is_running(), |panel| panel.child(stop_row(run.id)))
}

pub fn run_chip(run: &AgentRun, fill: Hsla) -> AnyElement {
    let column = v_flex()
        .max_w(px(CHIP_MAX_WIDTH))
        .gap(px(4.))
        .items_start()
        .child(chip_row(run, fill))
        .when(run.expanded, |column| column.child(detail_panel(run, fill)));
    div().max_w_full().child(column).into_any_element()
}
