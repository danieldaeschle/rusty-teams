//! The timer of a meeting: a line under the controls with the time, its buttons and a bar, and the
//! popover under the time that sets it.

use app_ui_kit::spoken::{SpokenControl as _, joined};
use calling::{TimerStatus, TimerTone, format_countdown, now_epoch_ms};
use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::popover::Popover;
use gpui_kit::component::{Disableable as _, Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::widgets::symbol;
use crate::app_state::AppState;
use crate::call::{ActiveCall, CallModel};
use crate::i18n::tr;
use crate::theme;

const LINE_HEIGHT: f32 = 40.;
const LINE_PADDING: f32 = 12.;
const BAR_HEIGHT: f32 = 16.;
const BUTTON_ICON: f32 = 18.;
const SETUP_WIDTH: f32 = 260.;
const TIME_SIZE: f32 = 28.;
const FIELD_WIDTH: f32 = 84.;
const FIELD_HEIGHT: f32 = 48.;
const FIELD_LINE_HEIGHT: f32 = 38.;
const MINUTE_MS: u64 = 60_000;
const SECOND_MS: u64 = 1_000;

fn tone_color(tone: TimerTone) -> Hsla {
    match tone {
        TimerTone::Normal => theme::accent(),
        TimerTone::Warning => theme::amber(),
        TimerTone::Overtime => theme::red(),
    }
}

fn line_button(id: &'static str, name: &str, tooltip: &str) -> Button {
    Button::new(id)
        .ghost()
        .small()
        .icon(symbol(name, BUTTON_ICON, theme::text()))
        .tooltip(tr(tooltip))
}

/// Shows while a timer runs, for everybody, and while it is set, for those who may change it.
pub fn meeting_timer_line(
    app: &Entity<AppState>,
    call: &ActiveCall,
    model: &CallModel,
) -> Option<AnyElement> {
    if !model.can_use_meeting_timer() {
        return None;
    }
    let timer = model.meeting_timer.as_ref();
    let can_edit = model.can_edit_meeting_timer();
    let setup_open = call.timer_setup_open && can_edit;
    if timer.is_none() && !setup_open {
        return None;
    }
    let now_ms = now_epoch_ms();
    let time = format_countdown(timer.map_or(call.timer_draft_ms as i64, |timer| {
        timer.remaining_ms(now_ms)
    }));
    let color = tone_color(timer.map_or(TimerTone::Normal, |timer| timer.tone(now_ms)));
    let progress = timer.map_or(1., |timer| timer.progress(now_ms));
    let time_face = |time: String| {
        div()
            .debug_selector(|| "call-timer/time".into())
            .text_size(theme::text_heading())
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(color)
            .child(time)
    };
    let time_left = time.clone();
    let time = match can_edit {
        false => div()
            .id("call-timer-time")
            .text_reading(joined([tr("calls.timer.menu_item"), time.clone()]))
            .child(time_face(time))
            .into_any_element(),
        true => {
            let (open_app, setup_app) = (app.clone(), app.clone());
            Popover::new("call-timer-popover")
                .accessibility_label(tr("calls.timer.menu_item"))
                .anchor(Anchor::TopLeft)
                .offset(px(8.))
                .open(setup_open)
                .on_open_change(move |open, _, cx| {
                    open_app.update(cx, |state, cx| state.set_meeting_timer_setup(*open, cx))
                })
                .trigger(
                    Button::new("call-timer-time")
                        .accessibility_label(tr("calls.timer.menu_item"))
                        .ghost()
                        .small()
                        .child(time_face(time)),
                )
                .content(move |_, window, cx| {
                    let app = setup_app.clone();
                    window.use_keyed_state("call-timer-setup", cx, |window, cx| {
                        TimerSetup::new(app, window, cx)
                    })
                })
                .into_any_element()
        }
    };
    let buttons = can_edit.then(|| {
        let (run_app, reset_app) = (app.clone(), app.clone());
        let run = match timer.map(|timer| timer.status) {
            Some(TimerStatus::InProgress) => {
                line_button("call-timer-run", "pause", "calls.timer.pause")
            }
            Some(_) => line_button("call-timer-run", "play_arrow", "calls.timer.resume"),
            None => line_button("call-timer-run", "play_arrow", "calls.timer.start")
                .disabled(call.timer_draft_ms < calling::MIN_TIMER_DURATION_MS),
        };
        h_flex()
            .flex_none()
            .gap(px(4.))
            .child(run.on_click(move |_, _, cx| {
                run_app.update(cx, |state, cx| state.run_or_pause_meeting_timer(cx))
            }))
            .child(
                Button::new("call-timer-reset")
                    .ghost()
                    .small()
                    .icon(IconName::RotateCcw)
                    .tooltip(tr("calls.timer.reset"))
                    .disabled(timer.is_none())
                    .on_click(move |_, _, cx| {
                        reset_app.update(cx, |state, cx| state.reset_meeting_timer(cx))
                    }),
            )
    });
    Some(
        h_flex()
            .id("call-timer-line")
            .debug_selector(|| "shell/islands/main/call-banners/timer".into())
            .w_full()
            .h(px(LINE_HEIGHT))
            .flex_none()
            .px(px(LINE_PADDING))
            .gap(px(8.))
            .items_center()
            .child(div().flex_none().child(time))
            .children(buttons)
            .child(
                // The rest of the time is on the right, as in Teams.
                h_flex()
                    .id("call-timer-bar")
                    .when(can_edit, |bar| bar.text_reading(time_left))
                    .flex_1()
                    .min_w_0()
                    .h(px(BAR_HEIGHT))
                    .justify_end()
                    .rounded(px(4.))
                    .overflow_hidden()
                    .bg(theme::background())
                    .child(
                        div()
                            .h_full()
                            .w(relative(progress))
                            .rounded(px(4.))
                            .bg(color),
                    ),
            )
            .into_any_element(),
    )
}

/// Minutes and seconds of a time.
fn split(duration_ms: u64) -> [u64; 2] {
    [duration_ms / MINUTE_MS, duration_ms % MINUTE_MS / SECOND_MS]
}

struct TimerSetup {
    app: Entity<AppState>,
    /// Minutes and seconds.
    fields: [Entity<InputState>; 2],
    _subscriptions: [Subscription; 3],
}

impl TimerSetup {
    fn new(app: Entity<AppState>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let draft_ms = Self::draft_of(&app, cx);
        let fields = split(draft_ms).map(|value| {
            cx.new(|cx| {
                InputState::new(window, cx)
                    .default_value(format!("{value:02}"))
                    .validate(|text, _| {
                        text.len() <= 3 && text.chars().all(|letter| letter.is_ascii_digit())
                    })
            })
        });
        fields[0].update(cx, |minutes, cx| {
            minutes.focus(window, cx);
            minutes.select_all(window, cx);
        });
        let subscriptions = [
            cx.subscribe_in(&fields[0], window, Self::on_input),
            cx.subscribe_in(&fields[1], window, Self::on_input),
            cx.observe(&app, |_, _, cx| cx.notify()),
        ];
        TimerSetup {
            app,
            fields,
            _subscriptions: subscriptions,
        }
    }

    fn draft_of(app: &Entity<AppState>, cx: &App) -> u64 {
        app.read(cx)
            .call
            .as_ref()
            .map_or(0, |call| call.timer_draft_ms)
    }

    fn on_input(
        &mut self,
        _: &Entity<InputState>,
        event: &InputEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            InputEvent::Change => {
                let [minutes, seconds] = [0, 1].map(|field: usize| {
                    let text = self.fields[field].read(cx).value();
                    text.parse::<u64>().unwrap_or(0)
                });
                let draft_ms = minutes * MINUTE_MS + seconds * SECOND_MS;
                self.app
                    .update(cx, |state, cx| state.set_meeting_timer_draft(draft_ms, cx));
            }
            InputEvent::PressEnter { .. } => self.start(cx),
            InputEvent::Blur => self.show_draft(window, cx),
            _ => {}
        }
    }

    /// Writes the time into the fields, also after "0:75" was typed.
    fn show_draft(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let values = split(Self::draft_of(&self.app, cx));
        for (field, value) in self.fields.iter().zip(values) {
            field.update(cx, |field, cx| {
                field.set_value(format!("{value:02}"), window, cx)
            });
        }
    }

    fn set(&mut self, draft_ms: u64, window: &mut Window, cx: &mut Context<Self>) {
        self.app
            .update(cx, |state, cx| state.set_meeting_timer_draft(draft_ms, cx));
        self.show_draft(window, cx);
    }

    fn start(&mut self, cx: &mut Context<Self>) {
        self.app.update(cx, AppState::start_meeting_timer);
    }

    fn step_button(
        &self,
        id: impl Into<ElementId>,
        icon: IconName,
        name: String,
        target_ms: Option<u64>,
        cx: &mut Context<Self>,
    ) -> Button {
        let button = Button::new(id)
            .ghost()
            .xsmall()
            .icon(icon)
            .accessibility_label(name);
        match target_ms {
            None => button.disabled(true),
            Some(target_ms) => button
                .on_click(cx.listener(move |this, _, window, cx| this.set(target_ms, window, cx))),
        }
    }

    fn field(&self, index: usize, step_ms: u64, draft_ms: u64, cx: &mut Context<Self>) -> Div {
        let up = Some(draft_ms + step_ms).filter(|up| *up <= calling::MAX_TIMER_DURATION_MS);
        let down = draft_ms.checked_sub(step_ms);
        let unit = tr(["calls.timer.minutes", "calls.timer.seconds"][index]);
        h_flex()
            .w(px(FIELD_WIDTH))
            .h(px(FIELD_HEIGHT))
            .items_center()
            .rounded(px(6.))
            .bg(theme::surface())
            .child(
                Input::new(&self.fields[index])
                    .aria_label(unit.clone())
                    .appearance(false)
                    .h_full()
                    .text_size(px(TIME_SIZE))
                    .line_height(px(FIELD_LINE_HEIGHT))
                    .font_weight(FontWeight::SEMIBOLD),
            )
            .child(
                v_flex()
                    .flex_none()
                    .child(self.step_button(
                        ("timer-up", index),
                        IconName::ChevronUp,
                        format!("{unit} +1"),
                        up,
                        cx,
                    ))
                    .child(self.step_button(
                        ("timer-down", index),
                        IconName::ChevronDown,
                        format!("{unit} -1"),
                        down,
                        cx,
                    )),
            )
    }
}

impl Render for TimerSetup {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let draft_ms = Self::draft_of(&self.app, cx);
        let running = self
            .app
            .read(cx)
            .call
            .as_ref()
            .is_some_and(|call| call.model.meeting_timer.is_some());
        let additions = [
            ("calls.timer.add_1_min", 1),
            ("calls.timer.add_5_min", 5),
            ("calls.timer.add_10_min", 10),
        ]
        .map(|(label, minutes)| {
            let target_ms = draft_ms + minutes * MINUTE_MS;
            Button::new(label)
                .ghost()
                .small()
                .label(tr(label))
                .disabled(target_ms > calling::MAX_TIMER_DURATION_MS)
                .on_click(cx.listener(move |this, _, window, cx| this.set(target_ms, window, cx)))
        });
        v_flex()
            .debug_selector(|| "call-timer/setup".into())
            .w(px(SETUP_WIDTH))
            .gap(px(12.))
            .child(
                h_flex()
                    .justify_center()
                    .items_center()
                    .gap(px(8.))
                    .child(self.field(0, MINUTE_MS, draft_ms, cx))
                    .child(
                        div()
                            .text_size(px(TIME_SIZE))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(":"),
                    )
                    .child(self.field(1, SECOND_MS, draft_ms, cx)),
            )
            .child(h_flex().justify_between().children(additions))
            .child(
                h_flex()
                    .justify_between()
                    .child(
                        Button::new("timer-cancel")
                            .outline()
                            .label(tr("calls.timer.cancel"))
                            .disabled(!running)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.app.update(cx, |state, cx| {
                                    state.cancel_meeting_timer(cx);
                                    state.set_meeting_timer_setup(false, cx);
                                })
                            })),
                    )
                    .child(
                        Button::new("timer-start")
                            .debug_selector(|| "call-timer/start".into())
                            .primary()
                            .label(tr("calls.timer.start"))
                            .disabled(draft_ms < calling::MIN_TIMER_DURATION_MS)
                            .on_click(cx.listener(|this, _, _, cx| this.start(cx))),
                    ),
            )
    }
}
