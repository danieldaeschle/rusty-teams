use app_ui_kit::spoken::{SpokenControl as _, joined, read_heading, read_text};
use gpui_kit::assets::IconName;
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::runs::{AgentRun, AgentRuns, PendingFollowUp, RunState};
use super::spinner::spinner;
use crate::i18n::tr;
use crate::theme;
use crate::views::scroll_edge::with_top_edge;
use crate::views::widgets::icon;

const AGENTS_SCROLL_DIVIDER: &str = "shell/islands/sidebar/agents/divider-scroll";
const AGENTS_EMPTY: &str = "shell/islands/sidebar/agents/empty";
const DONE_LIMIT: usize = 50;
const HISTORY_WINDOW: usize = 60;
const EMPTY_PAD_Y: f32 = 32.;
const STATUS_ICON: f32 = 12.;

pub enum AgentsPanelEvent {
    Open {
        conversation_id: String,
        message_id: String,
    },
}

pub struct AgentsPanel {
    runs: Entity<AgentRuns>,
    scroll: ScrollHandle,
    _subscription: Subscription,
}

impl EventEmitter<AgentsPanelEvent> for AgentsPanel {}

impl AgentsPanel {
    pub fn new(runs: Entity<AgentRuns>, cx: &mut Context<Self>) -> Self {
        let subscription = cx.observe(&runs, |_, _, cx| cx.notify());
        AgentsPanel {
            runs,
            scroll: ScrollHandle::new(),
            _subscription: subscription,
        }
    }

    fn show(&mut self, run: &AgentRun, cx: &mut Context<Self>) {
        cx.emit(AgentsPanelEvent::Open {
            conversation_id: run.conversation_id.clone(),
            message_id: run.message_id.clone(),
        });
    }

    fn follow_up_row(&self, follow_up: &PendingFollowUp, cx: &mut Context<Self>) -> Stateful<Div> {
        let title = self
            .runs
            .read(cx)
            .follow_up_chat_title(follow_up, cx)
            .map(|title| format!("{title} - "))
            .unwrap_or_default();
        let session_id = follow_up.session_id.clone();
        let conversation_id = follow_up.conversation_id.clone();
        let runs = self.runs.clone();
        let text = format!("{title}{}", follow_up.step());
        h_flex()
            .id(format!(
                "agent-follow-up-row:{}:{}",
                follow_up.session_id, follow_up.conversation_id
            ))
            .group_named(text.clone())
            .mx(px(6.))
            .px(px(10.))
            .py(px(4.))
            .gap(px(12.))
            .items_center()
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.))
                    .text_size(theme::text_small())
                    .text_color(theme::text_muted())
                    .child(text),
            )
            .child(
                div()
                    .id(format!(
                        "agent-follow-up-cancel:{}:{}",
                        follow_up.session_id, follow_up.conversation_id
                    ))
                    .button_named(tr("agents.panel.cancel_follow_up"))
                    .flex_none()
                    .cursor_pointer()
                    .text_size(theme::text_small())
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme::accent_text())
                    .child(tr("agents.panel.cancel_follow_up"))
                    .on_press(move |_, _, cx| {
                        runs.update(cx, |runs, cx| {
                            runs.cancel_follow_up(&session_id, &conversation_id, cx)
                        });
                    }),
            )
    }

    fn row(&self, run: &AgentRun, cx: &mut Context<Self>) -> Stateful<Div> {
        let shown = run.clone();
        let title = format!("{} - {}", run.action_label, run.chat_title);
        let status = match &run.state {
            RunState::Running => div().mt(px(2.)).child(spinner(STATUS_ICON)),
            RunState::Done => {
                div()
                    .mt(px(2.))
                    .child(icon(IconName::Check, STATUS_ICON, theme::accent_text()))
            }
            RunState::Failed { .. } => {
                div()
                    .mt(px(2.))
                    .child(icon(IconName::X, STATUS_ICON, theme::red_soft()))
            }
            RunState::Stopped => {
                div()
                    .mt(px(2.))
                    .child(icon(IconName::Square, STATUS_ICON, theme::text_faint()))
            }
        };
        let trailing = if run.is_running() {
            div()
                .text_size(theme::text_caption())
                .text_color(theme::text_faint())
                .child(run.elapsed_text())
        } else {
            div()
                .text_size(theme::text_small())
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(theme::accent_text())
                .child(tr("agents.panel.show"))
        };
        // Drawn as an icon only.
        let failed = match run.state {
            RunState::Failed { .. } => tr("agents.run.failed"),
            _ => String::new(),
        };
        h_flex()
            .id(("agent-run-row", run.id as usize))
            .button_named(joined([title.clone(), failed, run.shown_step()]))
            .mx(px(6.))
            .px(px(10.))
            .py(px(8.))
            .gap(px(12.))
            .items_start()
            .rounded(px(8.))
            .cursor_pointer()
            .hover(|row| row.bg(theme::row_hover()))
            .child(status.flex_none())
            .child(
                v_flex()
                    .flex_1()
                    .min_w(px(0.))
                    .gap(px(2.))
                    .child(
                        div()
                            .truncate()
                            .text_size(theme::text_label())
                            .text_color(theme::text())
                            .child(title),
                    )
                    .child(
                        div()
                            .truncate()
                            .text_size(theme::text_small())
                            .text_color(theme::text_muted())
                            .child(run.shown_step()),
                    ),
            )
            .child(trailing.flex_none())
            .on_press(cx.listener(move |this, _, _, cx| this.show(&shown, cx)))
    }
}

fn section_header(title: String) -> Stateful<Div> {
    read_heading(title.clone(), title)
        .truncate()
        .px(px(16.))
        .pt(px(8.))
        .pb(px(4.))
        .text_size(theme::text_caption())
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(theme::text_faint())
}

pub fn split_runs(runs: Vec<&AgentRun>) -> (Vec<&AgentRun>, Vec<&AgentRun>) {
    let (running, finished): (Vec<&AgentRun>, Vec<&AgentRun>) =
        runs.into_iter().partition(|run| run.is_running());
    (running, finished.into_iter().take(DONE_LIMIT).collect())
}

impl Render for AgentsPanel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let runs = self.runs.read(cx);
        let (running, finished) = split_runs(runs.recent(HISTORY_WINDOW));
        let follow_ups: std::collections::HashMap<u64, Vec<PendingFollowUp>> = running
            .iter()
            .chain(finished.iter())
            .map(|run| (run.id, runs.follow_ups_for_run(run)))
            .collect();
        let shown: std::collections::HashSet<(String, String)> = follow_ups
            .values()
            .flatten()
            .map(|follow_up| {
                (
                    follow_up.session_id.clone(),
                    follow_up.conversation_id.clone(),
                )
            })
            .collect();
        let orphaned: Vec<PendingFollowUp> = runs
            .all_follow_ups()
            .into_iter()
            .filter(|follow_up| {
                !shown.contains(&(
                    follow_up.session_id.clone(),
                    follow_up.conversation_id.clone(),
                ))
            })
            .collect();
        let (running, finished): (Vec<AgentRun>, Vec<AgentRun>) = (
            running.into_iter().cloned().collect(),
            finished.into_iter().cloned().collect(),
        );
        let empty = running.is_empty() && finished.is_empty();
        let list =
            v_flex()
                .id("agents-list")
                .debug_selector(|| "shell/islands/sidebar/agents".into())
                .flex_1()
                .min_h_0()
                .pb(px(12.))
                .overflow_y_scrollbar()
                .track_scroll(&self.scroll)
                .when(!running.is_empty(), |list| {
                    list.child(section_header(tr("agents.panel.running")))
                        .children(running.iter().flat_map(|run| {
                            let mut rows = vec![self.row(run, cx).into_any_element()];
                            rows.extend(follow_ups[&run.id].iter().map(|follow_up| {
                                self.follow_up_row(follow_up, cx).into_any_element()
                            }));
                            rows
                        }))
                })
                .when(!finished.is_empty(), |list| {
                    list.child(section_header(tr("common.done"))).children(
                        finished.iter().flat_map(|run| {
                            let mut rows = vec![self.row(run, cx).into_any_element()];
                            rows.extend(follow_ups[&run.id].iter().map(|follow_up| {
                                self.follow_up_row(follow_up, cx).into_any_element()
                            }));
                            rows
                        }),
                    )
                })
                .when(!orphaned.is_empty(), |list| {
                    list.child(section_header(tr("agents.panel.follow_ups")))
                        .children(
                            orphaned
                                .iter()
                                .map(|follow_up| self.follow_up_row(follow_up, cx)),
                        )
                })
                .when(empty, |list| {
                    list.child(
                        read_text("agents-empty", tr("agents.panel.empty"))
                            .debug_selector(|| AGENTS_EMPTY.into())
                            .w_full()
                            .py(px(EMPTY_PAD_Y))
                            .px(px(24.))
                            .text_center()
                            .text_size(theme::text_label())
                            .text_color(theme::text_muted()),
                    )
                });
        with_top_edge(list, &self.scroll, AGENTS_SCROLL_DIVIDER)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use app_base::ui_locale::apply_locale;
    use gpui_kit::{
        AppContext as _, Context, Entity, IntoElement, ParentElement as _, Render, Styled as _,
        TestAppContext, VisualTestContext, Window, div, px,
    };
    use store::Store;

    use super::{AGENTS_EMPTY, AgentsPanel, EMPTY_PAD_Y, split_runs};
    use crate::agents::AgentRuns;
    use crate::agents::fixtures::finished_run;
    use crate::agents::runs::RunState;
    use crate::app_state::{AppState, Mode};

    struct Host {
        width: f32,
        panel: Entity<AgentsPanel>,
    }

    impl Render for Host {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div()
                .w(px(self.width))
                .h(px(600.))
                .flex()
                .flex_col()
                .child(self.panel.clone())
        }
    }

    fn empty_text_height(cx: &mut VisualTestContext, host: &Entity<Host>, width: f32) -> f32 {
        host.update(cx, |host, cx| {
            host.width = width;
            host.panel.update(cx, |_, cx| cx.notify());
            cx.notify();
        });
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));
        let bounds = cx.debug_bounds(AGENTS_EMPTY).expect("empty state rendered");
        f32::from(bounds.size.height)
    }

    #[gpui_kit::test]
    fn the_empty_state_wraps_in_a_narrow_panel(cx: &mut TestAppContext) {
        let _guard = crate::i18n::locale_test_lock();
        // Restore English even if an assertion below panics.
        struct ResetLocale;
        impl Drop for ResetLocale {
            fn drop(&mut self) {
                apply_locale("en");
            }
        }
        let _reset = ResetLocale;
        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::theme::apply(cx);
        });
        let store = Arc::new(Store::open_in_memory().expect("in-memory store"));
        let mode = Mode {
            demo: false,
            read_only: false,
            demo_sync: None,
            ..Default::default()
        };
        let app = cx.new(|_| AppState::new(store, mode));
        let runs = cx.new(|cx| AgentRuns::new(app, cx));
        let (host, cx) = cx.add_window_view(|_, cx| Host {
            width: 1000.,
            panel: cx.new(|cx| AgentsPanel::new(runs, cx)),
        });
        // German is the longest shipped hint; both must wrap instead of overflowing.
        for locale in ["en", "de"] {
            apply_locale(locale);
            let one_line = empty_text_height(cx, &host, 1000.);
            let narrow = empty_text_height(cx, &host, 240.);
            let padding = 2. * EMPTY_PAD_Y;
            assert!(
                narrow - padding >= 2. * (one_line - padding),
                "{locale}: text did not wrap: {narrow} px tall at 240 px, {one_line} px on one line"
            );
        }
    }

    #[test]
    fn running_runs_go_first_and_done_is_capped_at_fifty() {
        let mut runs: Vec<_> = (0..60).map(finished_run).collect();
        runs[3].state = RunState::Running;
        let newest_first: Vec<_> = runs.iter().rev().collect();
        let (running, finished) = split_runs(newest_first);
        assert_eq!(running.len(), 1);
        assert_eq!(running[0].id, 3);
        assert_eq!(finished.len(), 50);
        assert_eq!(finished[0].id, 59);
    }
}
