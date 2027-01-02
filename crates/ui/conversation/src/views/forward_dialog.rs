use app_ui_kit::render::elements::emoji_text;
use app_ui_kit::spoken::read_news;
use gpui_kit::assets::IconName;
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::{
    Disableable as _,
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
use crate::i18n::{tr, tr_with};
use crate::message_actions::{ForwardItem, ForwardRequest, SharedRecap};
use crate::notice::short_error;
use crate::outbox::refresh_personal_conversation;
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
    /// `notice` says what went where.
    Sent {
        target: Selection,
        notice: String,
    },
}

pub struct ForwardDialog {
    app: Entity<AppState>,
    request: ForwardRequest,
    target: Entity<ChatTarget>,
    comment: Entity<InputState>,
    sending: bool,
    /// A new chat stays the target of these people when the message did not go through.
    created: Option<(Vec<String>, String)>,
    error: Option<String>,
    _subscriptions: [Subscription; 2],
}

impl EventEmitter<ForwardDialogEvent> for ForwardDialog {}

impl ForwardDialog {
    pub fn new(
        app: Entity<AppState>,
        request: ForwardRequest,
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
            request,
            target,
            comment,
            sending: false,
            created: None,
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
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Enter can still be held from picking the chat.
        if matches!(event, InputEvent::PressEnter { .. }) && !window.key_is_held() {
            self.send(cx);
        }
    }

    /// What is being sent cannot be taken back: the dialog waits, to tell of a failure and to keep
    /// the comment.
    fn close(&mut self, cx: &mut Context<Self>) {
        if !self.sending {
            cx.emit(ForwardDialogEvent::Close);
        }
    }

    fn on_key_down(&mut self, event: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        if event.keystroke.key == "escape" {
            self.close(cx);
        }
    }

    /// Teams refuses to forward files to other organizations.
    fn files_refused(&self, cx: &App) -> bool {
        let ForwardRequest::Messages(source) = &self.request else {
            return false;
        };
        let work = self.app.read(cx).mode.context != state::account_context::TeamsContext::Personal;
        work && source.messages.iter().any(|message| message.has_files)
            && self.target.read(cx).reaches_outside(cx)
    }

    fn send(&mut self, cx: &mut Context<Self>) {
        if self.sending || self.files_refused(cx) {
            return;
        }
        let Some(destination) = self.target.read(cx).destination(cx) else {
            return;
        };
        let notice = match &self.request {
            ForwardRequest::Messages(_) => tr_with(
                "forward.sent_to",
                &[("title", &self.target.read(cx).title())],
            ),
            ForwardRequest::Recap(_) => tr("recap.shared"),
        };
        let comment = self.comment.read(cx).value().trim().to_owned();
        let state = self.app.read(cx);
        if state.mode.read_only {
            self.error = Some(tr("forward.read_only"));
            cx.notify();
            return;
        }
        let Some(engine) = state.engine.clone() else {
            match destination {
                Destination::Existing(target) if state.personal_session.is_some() => {
                    self.send_personal(target, comment, notice, cx);
                }
                Destination::New(_) if state.personal_session.is_some() => {
                    self.error = Some(tr("state.profile.no_chat_yet"));
                    cx.notify();
                }
                Destination::Existing(target) if state.mode.demo => {
                    let request = self.request.clone();
                    self.app.update(cx, |state, cx| {
                        state.forward_locally(&request, &target, &comment, cx)
                    });
                    cx.emit(ForwardDialogEvent::Sent { target, notice });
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
        let request = self.request.clone();
        let known = self.created.clone();
        let (created, was_created) = tokio::sync::oneshot::channel();
        let receiver = runtime::spawn(async move {
            let (target, new_people) = match destination {
                Destination::Existing(target) => (target, Vec::new()),
                Destination::New(user_ids) => {
                    let known = known.filter(|(people, _)| *people == user_ids);
                    let chat_id = match (known, user_ids.as_slice()) {
                        (Some((_, chat_id)), _) => chat_id,
                        (None, [user_id]) => engine.create_one_on_one(user_id).await?,
                        (None, _) => engine.create_group(&user_ids, None).await?,
                    };
                    created.send((user_ids.clone(), chat_id.clone())).ok();
                    (Selection::Chat(chat_id), user_ids)
                }
            };
            let target_id = target.conversation_id();
            match request {
                ForwardRequest::Messages(source) => {
                    engine
                        .forward_messages(
                            &source.conversation_id,
                            target_id,
                            &source.message_ids(),
                            &comment,
                        )
                        .await?;
                }
                ForwardRequest::Recap(recap) => {
                    engine
                        .share_recording(
                            target_id,
                            &new_people,
                            (&recap.url, &recap.title),
                            &comment,
                            recap.can_grant,
                        )
                        .await?
                }
            }
            Ok::<_, teams_core::Error>(target)
        });
        cx.spawn(async move |this, cx| {
            let outcome = match receiver.await {
                Ok(Ok(target)) => Ok(target),
                Ok(Err(error)) => Err(short_error(&error)),
                Err(_) => Err(tr("state.cancelled")),
            };
            let created = was_created.await.ok();
            this.update(cx, |this, cx| {
                this.created = created.or(this.created.take());
                this.sending = false;
                match outcome {
                    Ok(target) => {
                        // Writing in the chat ends its mark as unread, and so does a forward.
                        this.app.update(cx, |state, cx| {
                            state.read_kept_unread(target.conversation_id(), cx)
                        });
                        cx.emit(ForwardDialogEvent::Sent { target, notice })
                    }
                    Err(reason) => this.error = Some(reason),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    /// Teams Free has no engine: the request goes through the page of the account.
    fn send_personal(
        &mut self,
        target: Selection,
        comment: String,
        notice: String,
        cx: &mut Context<Self>,
    ) {
        let state = self.app.read(cx);
        let (Some(session), ForwardRequest::Messages(source)) =
            (state.personal_session.clone(), self.request.clone())
        else {
            self.error = Some(tr("forward.not_connected"));
            cx.notify();
            return;
        };
        let store = state.store.clone();
        self.sending = true;
        self.error = None;
        let target_id = target.conversation_id().to_owned();
        let receiver = runtime::spawn(async move {
            chatsvc::personal::messages(&session)
                .forward_messages(
                    &source.conversation_id,
                    &target_id,
                    &source.message_ids(),
                    &teams_core::forward_comment_html(&comment),
                )
                .await?;
            refresh_personal_conversation(&session, &store, &target_id).await;
            Ok::<_, chatsvc::Error>(())
        });
        cx.spawn(async move |this, cx| {
            let outcome = receiver.await;
            this.update(cx, |this, cx| {
                this.sending = false;
                match outcome {
                    Ok(Ok(())) => {
                        this.app.update(cx, |state, cx| {
                            state.read_kept_unread(target.conversation_id(), cx);
                            state.outbox_changed(target.conversation_id().to_owned(), cx);
                        });
                        cx.emit(ForwardDialogEvent::Sent { target, notice })
                    }
                    Ok(Err(error)) => this.error = Some(short_error(&error)),
                    Err(_) => this.error = Some(tr("state.cancelled")),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    fn header(&self, cx: &mut Context<Self>) -> Div {
        let (title, subtitle) = match &self.request {
            ForwardRequest::Messages(_) => ("forward.title", "forward.subtitle"),
            ForwardRequest::Recap(recap) if recap.can_grant => {
                ("recap.share", "recap.share_subtitle")
            }
            ForwardRequest::Recap(_) => ("recap.share", "recap.share_link_only"),
        };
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
                            .child(tr(title)),
                    )
                    .child(
                        div()
                            .text_size(theme::text_small())
                            .text_color(theme::text_muted())
                            .child(tr(subtitle)),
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
                    .map(|button| match self.sending {
                        true => button.opacity(DISABLED_OPACITY),
                        false => button
                            .cursor_pointer()
                            .hover(|button| button.bg(theme::popup_hover())),
                    })
                    .on_click(cx.listener(|this, _, _, cx| this.close(cx)))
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
            .child(tr(match self.request {
                ForwardRequest::Messages(_) => "forward.action",
                ForwardRequest::Recap(_) => "image_menu.share",
            }));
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
        let quotes: Vec<Div> = match &self.request {
            ForwardRequest::Messages(source) => {
                let lines = preview_lines(source.messages.len());
                source
                    .messages
                    .iter()
                    .map(|item| preview_quote(item, lines))
                    .collect()
            }
            ForwardRequest::Recap(recap) => vec![recap_quote(recap)],
        };
        v_flex()
            .id("forward-preview")
            .debug_selector(|| FORWARD_PREVIEW_TAG.into())
            .w_full()
            // Without this the scroll area claims the height of the whole card.
            .h_auto()
            .max_h(px(PREVIEW_MAX_HEIGHT))
            .overflow_y_scrollbar()
            .gap(px(PREVIEW_GAP))
            .children(quotes)
    }
}

pub fn preview_lines(message_count: usize) -> usize {
    if message_count > 1 {
        MULTI_PREVIEW_LINES
    } else {
        PREVIEW_LINES
    }
}

fn recap_quote(recap: &SharedRecap) -> Div {
    quote_frame()
        .child(
            div()
                .truncate()
                .text_size(theme::text_small())
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(theme::text_soft())
                .child(recap.title.clone()),
        )
        .child(
            div()
                .truncate()
                .text_size(theme::text_caption())
                .text_color(theme::text_muted())
                .child(recap.date_line.clone()),
        )
}

fn quote_frame() -> Div {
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
}

fn preview_quote(item: &ForwardItem, lines: usize) -> Div {
    let text = match item.text.trim() {
        "" => tr("forward.attachment"),
        text => text.to_owned(),
    };
    quote_frame()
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
        let refused = self.files_refused(cx);
        let enabled = !target.is_empty() && !self.sending && !refused;
        let problem = match refused {
            true => Some(tr("forward.files_outside")),
            false => self.error.clone(),
        };
        let to_group = target.is_group_of_people();
        let is_recap = matches!(self.request, ForwardRequest::Recap(_));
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
                    .on_click(cx.listener(|this, _, _, cx| this.close(cx))),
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
                    .when(to_group && !is_recap, |card| {
                        card.child(
                            div()
                                .text_size(theme::text_small())
                                .text_color(theme::text_muted())
                                .child(tr("forward.to_group_chat")),
                        )
                    })
                    .child(self.preview())
                    .child(Input::new(&self.comment))
                    .children(problem.map(|error| {
                        read_news("forward-problem", error)
                            .text_size(theme::text_small())
                            .text_color(theme::red_tint())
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
                                    .disabled(self.sending)
                                    .on_click(cx.listener(|this, _, _, cx| this.close(cx))),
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
