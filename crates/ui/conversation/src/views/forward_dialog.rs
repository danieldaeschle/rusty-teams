use app_ui_kit::render::elements::emoji_text;
use gpui_kit::assets::IconName;
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::{
    button::{Button, ButtonVariants as _},
    h_flex,
    input::{Input, InputEvent, InputState},
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::chat_target::{ChatTarget, ChatTargetEvent, Destination};
use super::switcher::Candidate;
use super::widgets::{icon, symbol};
use crate::app_state::{AppState, Selection};
use crate::i18n::tr;
use crate::message_actions::{ForwardItem, ForwardSource};
use crate::notice::short_error;
use crate::runtime;
use crate::theme::{self, ElevatedSurface as _};
use crate::window_corners::WindowCorners as _;

const CARD_WIDTH: f32 = 480.;
const CARD_RADIUS: f32 = 10.;
const CARD_PADDING: f32 = 16.;
const CARD_MARGIN: f32 = 32.;
const SECTION_GAP: f32 = 12.;
const BACKDROP_OPACITY: f32 = 0.55;
const PREVIEW_LINES: usize = 4;
const MULTI_PREVIEW_LINES: usize = 2;
const PREVIEW_GAP: f32 = 6.;
const PREVIEW_MAX_HEIGHT: f32 = 240.;
pub const FORWARD_CARD_TAG: &str = "forward-dialog";
pub const FORWARD_PREVIEW_TAG: &str = "forward-dialog/preview";
const CLOSE_SIZE: f32 = 28.;
const BUTTON_HEIGHT: f32 = 32.;
const DISABLED_OPACITY: f32 = 0.4;

pub enum ForwardDialogEvent {
    Close,
    Sent { target: Selection, title: String },
}

pub struct ForwardDialog {
    app: Entity<AppState>,
    source: ForwardSource,
    target: Entity<ChatTarget>,
    comment: Entity<InputState>,
    sending: bool,
    error: Option<String>,
    _subscriptions: [Subscription; 2],
}

impl EventEmitter<ForwardDialogEvent> for ForwardDialog {}

impl ForwardDialog {
    pub fn new(
        app: Entity<AppState>,
        source: ForwardSource,
        candidates: Vec<(String, Candidate)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let target = cx.new(|cx| ChatTarget::new(app.clone(), candidates, window, cx));
        let comment =
            cx.new(|cx| InputState::new(window, cx).placeholder(tr("forward.message_placeholder")));
        let subscriptions = [
            cx.subscribe_in(&target, window, Self::on_target_event),
            cx.subscribe_in(&comment, window, Self::on_comment_event),
        ];
        target.update(cx, |target, cx| target.focus(window, cx));
        ForwardDialog {
            app,
            source,
            target,
            comment,
            sending: false,
            error: None,
            _subscriptions: subscriptions,
        }
    }

    fn on_target_event(
        &mut self,
        _: &Entity<ChatTarget>,
        event: &ChatTargetEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.error = None;
        if matches!(event, ChatTargetEvent::Done) {
            self.comment.update(cx, |input, cx| input.focus(window, cx));
        }
        cx.notify();
    }

    fn on_comment_event(
        &mut self,
        _: &Entity<InputState>,
        event: &InputEvent,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if matches!(event, InputEvent::PressEnter { .. }) {
            self.send(cx);
        }
    }

    fn on_key_down(&mut self, event: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        if event.keystroke.key == "escape" {
            cx.emit(ForwardDialogEvent::Close);
        }
    }

    fn send(&mut self, cx: &mut Context<Self>) {
        if self.sending {
            return;
        }
        let Some(destination) = self.target.read(cx).destination(cx) else {
            return;
        };
        let title = self.target.read(cx).title();
        let comment = self.comment.read(cx).value().trim().to_owned();
        let state = self.app.read(cx);
        if state.mode.read_only {
            self.error = Some(tr("forward.read_only"));
            cx.notify();
            return;
        }
        let Some(engine) = state.engine.clone() else {
            match destination {
                Destination::Existing(target) if state.mode.demo => {
                    let source = self.source.clone();
                    self.app.update(cx, |state, cx| {
                        state.forward_locally(&source, &target, &comment, cx)
                    });
                    cx.emit(ForwardDialogEvent::Sent { target, title });
                }
                Destination::New(_) if state.mode.demo => {
                    self.error = Some(tr("state.profile.no_chat_yet"));
                    cx.notify();
                }
                _ => {
                    self.error = Some(tr("forward.not_connected"));
                    cx.notify();
                }
            }
            return;
        };
        self.sending = true;
        self.error = None;
        let source_id = self.source.conversation_id.clone();
        let message_ids = self.source.message_ids();
        let receiver = runtime::spawn(async move {
            let target = match destination {
                Destination::Existing(target) => target,
                Destination::New(user_ids) => Selection::Chat(match user_ids.as_slice() {
                    [user_id] => engine.create_one_on_one(user_id).await?,
                    _ => engine.create_group(&user_ids, None).await?,
                }),
            };
            engine
                .forward_messages(&source_id, target.conversation_id(), &message_ids, &comment)
                .await?;
            Ok::<_, teams_core::Error>(target)
        });
        cx.spawn(async move |this, cx| {
            let outcome = match receiver.await {
                Ok(Ok(target)) => Ok(target),
                Ok(Err(error)) => Err(short_error(&error)),
                Err(_) => Err(tr("state.cancelled")),
            };
            this.update(cx, |this, cx| {
                this.sending = false;
                match outcome {
                    Ok(target) => cx.emit(ForwardDialogEvent::Sent { target, title }),
                    Err(reason) => this.error = Some(reason),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    fn header(&self, cx: &mut Context<Self>) -> Div {
        h_flex()
            .w_full()
            .items_center()
            .gap(px(SECTION_GAP))
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap(px(2.))
                    .child(
                        div()
                            .text_size(px(15.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(tr("forward.title")),
                    )
                    .child(
                        div()
                            .text_size(theme::text_small())
                            .text_color(theme::text_muted())
                            .child(tr("forward.subtitle")),
                    ),
            )
            .child(
                div()
                    .id("forward-close")
                    .size(px(CLOSE_SIZE))
                    .flex_none()
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded_full()
                    .cursor_pointer()
                    .hover(|button| button.bg(theme::popup_hover()))
                    .on_click(cx.listener(|_, _, _, cx| cx.emit(ForwardDialogEvent::Close)))
                    .child(symbol("close", 16., theme::text_muted())),
            )
    }

    fn send_button(&self, enabled: bool, cx: &mut Context<Self>) -> Stateful<Div> {
        let button = h_flex()
            .id("forward-send")
            .h(px(BUTTON_HEIGHT))
            .px(px(16.))
            .gap(px(6.))
            .items_center()
            .rounded(px(6.))
            .bg(theme::accent())
            .text_color(theme::on_accent())
            .text_size(theme::text_label())
            .font_weight(FontWeight::SEMIBOLD)
            .when(self.sending, |button| {
                button.child(icon(IconName::Loader, 14., theme::on_accent()))
            })
            .child(tr("forward.action"));
        if enabled {
            button
                .cursor_pointer()
                .hover(|button| button.bg(theme::accent_text()))
                .on_click(cx.listener(|this, _, _, cx| this.send(cx)))
        } else {
            button.opacity(DISABLED_OPACITY)
        }
    }

    fn preview(&self) -> impl IntoElement + use<> {
        let lines = preview_lines(self.source.messages.len());
        v_flex()
            .id("forward-preview")
            .debug_selector(|| FORWARD_PREVIEW_TAG.into())
            .w_full()
            // Without this the scroll area claims the height of the whole card.
            .h_auto()
            .max_h(px(PREVIEW_MAX_HEIGHT))
            .overflow_y_scrollbar()
            .gap(px(PREVIEW_GAP))
            .children(
                self.source
                    .messages
                    .iter()
                    .map(|item| preview_quote(item, lines)),
            )
    }
}

pub fn preview_lines(message_count: usize) -> usize {
    if message_count > 1 {
        MULTI_PREVIEW_LINES
    } else {
        PREVIEW_LINES
    }
}

fn preview_quote(item: &ForwardItem, lines: usize) -> Div {
    let text = match item.text.trim() {
        "" => tr("forward.attachment"),
        text => text.to_owned(),
    };
    v_flex()
        .w_full()
        .flex_none()
        .px(px(10.))
        .py(px(6.))
        .gap(px(2.))
        .border_l(px(3.))
        .border_color(theme::accent())
        .rounded_r(px(4.))
        .bg(theme::quote_fill())
        .child(
            h_flex()
                .gap(px(8.))
                .items_baseline()
                .child(
                    div()
                        .text_size(theme::text_small())
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme::text_soft())
                        .child(item.author.clone()),
                )
                .child(
                    div()
                        .text_size(theme::text_caption())
                        .text_color(theme::text_muted())
                        .child(item.time.clone()),
                ),
        )
        .child(
            div()
                .line_clamp(lines)
                .text_ellipsis()
                .text_size(theme::text_small())
                .text_color(theme::text_muted())
                .child(emoji_text(text)),
        )
}

impl Render for ForwardDialog {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let target = self.target.read(cx);
        let enabled = !target.is_empty() && !self.sending;
        let to_group = target.is_group_of_people();
        div()
            .id("forward-layer")
            .absolute()
            .top_0()
            .left_0()
            .size_full()
            .flex()
            .items_center()
            .justify_center()
            .child(
                div()
                    .id("forward-backdrop")
                    .window_corners(window, cx)
                    .absolute()
                    .top_0()
                    .left_0()
                    .size_full()
                    .bg(black().opacity(BACKDROP_OPACITY))
                    .occlude()
                    .on_click(cx.listener(|_, _, _, cx| cx.emit(ForwardDialogEvent::Close))),
            )
            .child(
                v_flex()
                    .id("forward-card")
                    .debug_selector(|| FORWARD_CARD_TAG.into())
                    .w(px(CARD_WIDTH))
                    .max_w(relative(1.))
                    .max_h(relative(1.))
                    .m(px(CARD_MARGIN))
                    .p(px(CARD_PADDING))
                    .gap(px(SECTION_GAP))
                    .rounded(px(CARD_RADIUS))
                    .dialog_surface()
                    .text_color(theme::text())
                    .occlude()
                    .on_key_down(cx.listener(Self::on_key_down))
                    .child(self.header(cx))
                    .child(self.target.clone())
                    .when(to_group, |card| {
                        card.child(
                            div()
                                .text_size(theme::text_small())
                                .text_color(theme::text_muted())
                                .child(tr("forward.to_group_chat")),
                        )
                    })
                    .child(self.preview())
                    .child(Input::new(&self.comment))
                    .children(self.error.clone().map(|error| {
                        div()
                            .text_size(theme::text_small())
                            .text_color(theme::red_tint())
                            .child(error)
                    }))
                    .child(
                        h_flex()
                            .w_full()
                            .justify_end()
                            .gap(px(8.))
                            .child(
                                Button::new("forward-cancel")
                                    .ghost()
                                    .label(tr("common.cancel"))
                                    .on_click(cx.listener(|_, _, _, cx| {
                                        cx.emit(ForwardDialogEvent::Close)
                                    })),
                            )
                            .child(self.send_button(enabled, cx)),
                    ),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::{MULTI_PREVIEW_LINES, PREVIEW_LINES, preview_lines};

    #[test]
    fn several_forwarded_messages_get_shorter_previews() {
        assert_eq!(preview_lines(1), PREVIEW_LINES);
        assert_eq!(preview_lines(5), MULTI_PREVIEW_LINES);
    }
}
