use std::ops::Range;
use std::time::{Duration, Instant};

use app_ui_kit::render::paint_inline_image;
use gpui_kit::component::{
    h_flex,
    input::{InputEvent, Textarea, TextareaState},
    tooltip::Tooltip,
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::agent_toast::agent_toast_content;
use super::center::NotificationCenter;
use super::layout::{
    ACTION_BUTTON, AVATAR_GAP, AVATAR_SIZE, PREVIEW_MAX_LINES, PREVIEW_SIZE, TOAST_PADDING,
    show_reply_controls,
};
use super::platform;
use super::ring_view::toast_radius;
use super::rules::ChatKind;
use super::stack::{ReplyState, ToastModel};
use super::text::{DrawnPreview, PICTURE_ROOM, ToastText, describe, mention_ranges};
use crate::i18n::{tr, tr_with};
use crate::sidebar_model::{AvatarSpec, Face};
use crate::theme::{self, ElevatedSurface as _};
use crate::views::avatar::{spec_avatar, with_presence};
use crate::views::submitted_text::submitted_text;
use crate::views::widgets::symbol;

const CLOSE_SIZE: f32 = 24.;
const REACTION_LEAVE_DELAY: Duration = Duration::from_millis(120);

pub struct ToastView {
    center: Entity<NotificationCenter>,
    id: u64,
    input: Entity<TextareaState>,
    focus_handle: FocusHandle,
    last_title: String,
    reaction_menu_open: bool,
    reaction_trigger_hovered: bool,
    reaction_menu_hovered: bool,
    reaction_leave: Option<Task<()>>,
    reaction_pending: bool,
    reaction_failed: bool,
    /// Drawn inside the main window: no window title or activation of its own.
    embedded: bool,
    _subscriptions: Vec<Subscription>,
}

impl ToastView {
    pub fn new(
        center: Entity<NotificationCenter>,
        id: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let input = cx.new(|cx| {
            TextareaState::new(window, cx)
                .auto_grow(1, 1)
                .submit_on_enter(true)
                .placeholder(tr("notify.reply_placeholder"))
        });
        let input_focus = input.focus_handle(cx);
        let subscriptions = vec![
            cx.subscribe_in(
                &input,
                window,
                |this, input, event: &InputEvent, window, cx| {
                    let value = input.read(cx).value();
                    if submitted_text(event, &value).is_some() {
                        this.submit(window, cx);
                    }
                },
            ),
            cx.on_focus_in(&input_focus, window, |this, _, cx| this.begin_reply(cx)),
            cx.on_focus_out(&input_focus, window, |this, _, _, cx| {
                if this.input.read(cx).value().trim().is_empty() {
                    this.center
                        .update(cx, |center, cx| center.close_reply(this.id, cx));
                }
            }),
            cx.observe(&center, |_, _, cx| cx.notify()),
        ];
        ToastView {
            center,
            id,
            input,
            focus_handle: cx.focus_handle(),
            last_title: String::new(),
            reaction_menu_open: false,
            reaction_trigger_hovered: false,
            reaction_menu_hovered: false,
            reaction_leave: None,
            reaction_pending: false,
            reaction_failed: false,
            embedded: false,
            _subscriptions: subscriptions,
        }
    }

    pub fn embedded(mut self) -> Self {
        self.embedded = true;
        self
    }

    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let text = self.input.read(cx).value().trim().to_owned();
        if text.is_empty() {
            return;
        }
        self.close_reaction_menu(cx);
        self.input
            .update(cx, |state, cx| state.set_value("", window, cx));
        let id = self.id;
        self.center
            .update(cx, |center, cx| center.submit_reply(id, text, cx));
    }

    fn begin_reply(&mut self, cx: &mut Context<Self>) {
        self.close_reaction_menu(cx);
        self.center
            .update(cx, |center, cx| center.open_reply(self.id, cx));
    }

    fn activate_reply(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.begin_reply(cx);
        if !self.embedded
            && let Some(native) = platform::native_handle(window)
        {
            platform::set_activatable(native, true);
        }
    }

    fn submit_or_focus_reply(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.input.read(cx).value().trim().is_empty() {
            self.activate_reply(window, cx);
            cx.defer_in(window, |this, window, cx| {
                this.input.update(cx, |input, cx| input.focus(window, cx));
            });
        } else {
            self.submit(window, cx);
        }
    }

    fn close_reply(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.input
            .update(cx, |state, cx| state.set_value("", window, cx));
        let id = self.id;
        self.center
            .update(cx, |center, cx| center.close_reply(id, cx));
        window.focus(&self.focus_handle, cx);
    }

    fn retry(&mut self, cx: &mut Context<Self>) {
        let id = self.id;
        self.center.update(cx, |center, cx| {
            if let Some(text) = center.reply_text(id) {
                center.submit_reply(id, text, cx);
            }
        });
    }
}

fn flat_button(
    id: &'static str,
    label: String,
    symbol_name: &'static str,
    accent: bool,
    mention: bool,
) -> Stateful<Div> {
    let color = if accent {
        theme::accent_text()
    } else {
        theme::text_soft()
    };
    let hover_fill = if mention {
        theme::bubble_own()
    } else {
        theme::border_strong()
    };
    h_flex()
        .id(id)
        .min_w_0()
        .h(px(ACTION_BUTTON))
        .px(px(10.))
        .gap(px(6.))
        .items_center()
        .rounded(px(6.))
        .cursor_pointer()
        .text_size(theme::text_small())
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(color)
        .hover(move |button| button.bg(hover_fill))
        .child(symbol(symbol_name, 15., color))
        .child(div().min_w_0().truncate().child(label))
}

fn keep_clicks_in_toast(area: Stateful<Div>) -> Stateful<Div> {
    area.on_click(|_, _, cx| cx.stop_propagation())
}

/// Top center of a picture's room, `None` when a word wider than the card broke inside it. Measured
/// after its first character, because GPUI puts an index at a line break on the line before.
fn room_center(layout: &TextLayout, room: &Range<usize>) -> Option<Point<Pixels>> {
    let mut characters = PICTURE_ROOM.chars();
    let first = characters.next()?.len_utf8();
    let after_first = layout.position_for_index(room.start + first)?;
    let end = layout.position_for_index(room.end)?;
    if after_first.y != end.y {
        return None;
    }
    let character_width = (end.x - after_first.x) / characters.count() as f32;
    let left = after_first.x - character_width;
    Some(point(left + (end.x - left) / 2., after_first.y))
}

fn highlighted_preview(preview: DrawnPreview, mention: bool) -> AnyElement {
    let DrawnPreview { text, images } = preview;
    let mut styled = StyledText::new(text.clone());
    if mention {
        let style = HighlightStyle {
            color: Some(theme::accent_soft()),
            font_weight: Some(FontWeight::SEMIBOLD),
            ..Default::default()
        };
        let highlights: Vec<_> = mention_ranges(&text)
            .into_iter()
            .map(|range| (range, style))
            .collect();
        styled = styled.with_highlights(highlights);
    }
    let layout = styled.layout().clone();
    let pictures = canvas(
        |_, _, _| {},
        move |_, _, window, cx| {
            let shown = layout.text();
            for (range, path) in images {
                // The line limit may have cut the text before or inside this emoji.
                if shown.get(range.clone()) != Some(PICTURE_ROOM) {
                    continue;
                }
                let Some(top_center) = room_center(&layout, &range) else {
                    continue;
                };
                let picture = Resource::Path(path.into());
                paint_inline_image(&picture, top_center, layout.line_height(), window, cx);
            }
        },
    )
    .absolute()
    .inset_0();
    div()
        .relative()
        .text_size(px(PREVIEW_SIZE))
        .line_height(px(18.))
        .text_color(theme::text())
        .line_clamp(PREVIEW_MAX_LINES)
        .text_ellipsis()
        .child(styled)
        .child(pictures)
        .into_any_element()
}

fn side_chip(label: String, mention: bool) -> Div {
    div()
        .h(px(16.))
        .px(px(8.))
        .flex()
        .items_center()
        .rounded(px(10.))
        .bg(if mention {
            theme::bubble_own()
        } else {
            theme::border_strong()
        })
        .text_color(if mention {
            theme::accent_soft()
        } else {
            theme::text()
        })
        .text_size(px(11.))
        .line_height(px(16.))
        .font_weight(FontWeight::SEMIBOLD)
        .child(label)
}

impl ToastView {
    fn avatar(&self, model: &ToastModel, fill: Hsla, cx: &App) -> AnyElement {
        let center = self.center.read(cx);
        let directory = center.directory(cx);
        let sender = Face {
            user_id: model.sender_id.clone(),
            name: model.sender_name.clone(),
        };
        match &model.kind {
            ChatKind::Group { .. } => {
                let chat = Face {
                    user_id: None,
                    name: model.chat_title.clone(),
                };
                spec_avatar(
                    directory,
                    &AvatarSpec::Pair(sender, chat),
                    AVATAR_SIZE,
                    fill,
                )
            }
            _ => {
                let presence = model
                    .sender_id
                    .as_deref()
                    .map(|user_id| directory.badge_presence_of(user_id))
                    .unwrap_or(crate::data::Presence::Live(
                        crate::data::PresenceKind::Unknown,
                    ));
                let face = spec_avatar(directory, &AvatarSpec::Single(sender), AVATAR_SIZE, fill);
                with_presence(face, presence, AVATAR_SIZE, fill).into_any_element()
            }
        }
    }

    fn close_button(&self) -> Stateful<Div> {
        let id = self.id;
        let center = self.center.clone();
        div()
            .id("toast-close")
            .debug_selector(|| "toast/close".into())
            .size(px(CLOSE_SIZE))
            .flex_none()
            .flex()
            .items_center()
            .justify_center()
            .rounded_full()
            .bg(theme::border_strong())
            .cursor_pointer()
            .hover(|button| button.bg(theme::text_faint()))
            .child(symbol("close", 16., theme::text()))
            .on_click(move |_, _, cx| {
                cx.stop_propagation();
                center.update(cx, |center, cx| center.dismiss(id, cx));
            })
    }

    fn message_metadata(model: &ToastModel) -> AnyElement {
        if model.mentions_me {
            return side_chip(tr("notify.mention"), true).into_any_element();
        }
        if model.count > 1 {
            return side_chip(
                tr_with("notify.new_count", &[("count", &model.count.to_string())]),
                false,
            )
            .into_any_element();
        }
        div()
            .text_size(theme::text_small())
            .text_color(theme::text_muted())
            .child(model.time.clone())
            .into_any_element()
    }

    fn body(
        &self,
        model: &ToastModel,
        text: &ToastText,
        reaction_trigger: Option<Stateful<Div>>,
        cx: &mut App,
    ) -> Div {
        let subtitle_icon = match &model.kind {
            ChatKind::Group { .. } => Some("group"),
            ChatKind::Channel { .. } => Some("tag"),
            ChatKind::Direct => None,
        };
        let preview = if text.image_only {
            h_flex()
                .gap(px(6.))
                .items_center()
                .child(symbol("image", 16., theme::text_muted()))
                .child(
                    div()
                        .text_size(theme::text_label())
                        .text_color(theme::text())
                        .child(text.preview.clone()),
                )
                .into_any_element()
        } else {
            let preview = self
                .center
                .clone()
                .update(cx, |center, cx| center.drawn_preview(model, text, cx));
            highlighted_preview(preview, model.mentions_me)
        };
        v_flex()
            .flex_1()
            .min_w_0()
            .gap(px(2.))
            .child(
                h_flex()
                    .w_full()
                    .h(px(ACTION_BUTTON))
                    .gap(px(8.))
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(theme::text_body())
                            .line_height(px(20.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme::text())
                            .child(text.title.clone()),
                    )
                    .child(
                        h_flex()
                            .flex_none()
                            .gap(px(4.))
                            .items_center()
                            .children(reaction_trigger)
                            .child(self.close_button()),
                    ),
            )
            .child(
                h_flex()
                    .gap(px(4.))
                    .items_center()
                    .h(px(16.))
                    .text_size(theme::text_small())
                    .text_color(theme::text_muted())
                    .children(subtitle_icon.map(|name| symbol(name, 14., theme::text_muted())))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .child(text.subtitle.clone()),
                    )
                    .child(div().flex_none().child(Self::message_metadata(model))),
            )
            .child(
                div()
                    .debug_selector(|| "toast/preview".into())
                    .child(preview),
            )
    }

    fn reaction_trigger(
        &self,
        model: &ToastModel,
        glyphs: Vec<String>,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let color = if self.reaction_failed {
            theme::red()
        } else {
            theme::text_soft()
        };
        div()
            .id("toast-reaction-control")
            .relative()
            .flex_none()
            .child(
                Self::reaction_button("toast-reaction-trigger", model.mentions_me)
                    .size(px(CLOSE_SIZE))
                    .debug_selector(|| "toast/reaction-trigger".into())
                    .child(symbol("mood", 16., color))
                    .on_hover(cx.listener(|this, hovered, _, cx| {
                        this.reaction_hover(*hovered, true, cx);
                    }))
                    .on_click(cx.listener(|this, _, _, cx| {
                        cx.stop_propagation();
                        this.reaction_hover(true, true, cx);
                    })),
            )
            .when(self.reaction_menu_open, |control| {
                control.child(deferred(self.reaction_menu(model, glyphs, cx)).with_priority(1))
            })
    }

    fn reaction_menu(
        &self,
        model: &ToastModel,
        glyphs: Vec<String>,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let message_id = model.message_id.clone();
        let mention = model.mentions_me;
        keep_clicks_in_toast(div().id("toast-reactions"))
            .absolute()
            .right_0()
            .top(px(CLOSE_SIZE))
            .pt(px(3.))
            .child(
                v_flex()
                    .id("toast-reaction-buttons")
                    .debug_selector(|| "toast/reactions".into())
                    .p(px(4.))
                    .gap(px(4.))
                    .rounded(px(9.))
                    .flyout_surface()
                    .on_hover(cx.listener(|this, hovered, _, cx| {
                        this.reaction_hover(*hovered, false, cx);
                    }))
                    .child(h_flex().gap(px(2.)).items_center().children(
                        glyphs.into_iter().enumerate().map(|(index, glyph)| {
                            let message_id = message_id.clone();
                            Self::reaction_button(("toast-reaction", index), mention)
                                .debug_selector(move || format!("toast/reaction/{index}").into())
                                .text_size(px(17.))
                                .child(app_ui_kit::render::elements::emoji_text(glyph.clone()))
                                .when(self.reaction_pending, |button| button.opacity(0.5))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.submit_reaction(&message_id, &glyph, cx);
                                }))
                        }),
                    ))
                    .when(self.reaction_failed, |menu| {
                        menu.child(
                            div()
                                .debug_selector(|| "toast/reaction-error".into())
                                .px(px(6.))
                                .pb(px(2.))
                                .max_w(px(260.))
                                .text_size(px(11.5))
                                .text_color(theme::red())
                                .child(tr("calls.notice.reaction_failed")),
                        )
                    }),
            )
    }

    fn reaction_button(id: impl Into<ElementId>, mention: bool) -> Stateful<Div> {
        let hover = if mention {
            theme::bubble_own()
        } else {
            theme::border_strong()
        };
        h_flex()
            .id(id)
            .size(px(ACTION_BUTTON))
            .flex_none()
            .items_center()
            .justify_center()
            .rounded_full()
            .cursor_pointer()
            .bg(theme::surface_raised())
            .hover(move |button| button.bg(hover))
    }

    fn reaction_hover(&mut self, hovered: bool, trigger: bool, cx: &mut Context<Self>) {
        if trigger {
            self.reaction_trigger_hovered = hovered;
        } else {
            self.reaction_menu_hovered = hovered;
        }
        if self.reaction_trigger_hovered || self.reaction_menu_hovered {
            self.reaction_leave = None;
            if self.reaction_trigger_hovered && !self.reaction_menu_open {
                self.reaction_menu_open = true;
                self.set_reaction_active(true, cx);
                cx.notify();
            }
        } else if self.reaction_menu_open && self.reaction_leave.is_none() {
            // Leave time to cross from the header button into the overlay.
            self.reaction_leave = Some(cx.spawn(async move |this, cx| {
                cx.background_executor().timer(REACTION_LEAVE_DELAY).await;
                this.update(cx, |this, cx| this.close_reaction_menu(cx))
                    .ok();
            }));
        }
    }

    fn set_reaction_active(&self, active: bool, cx: &mut Context<Self>) {
        self.center.update(cx, |center, cx| {
            center.set_reaction_active(self.id, active, cx)
        });
    }

    fn close_reaction_menu(&mut self, cx: &mut Context<Self>) -> bool {
        self.reaction_leave = None;
        self.reaction_trigger_hovered = false;
        self.reaction_menu_hovered = false;
        if !std::mem::take(&mut self.reaction_menu_open) {
            return false;
        }
        self.set_reaction_active(self.reaction_pending, cx);
        cx.notify();
        true
    }

    fn submit_reaction(&mut self, message_id: &str, glyph: &str, cx: &mut Context<Self>) {
        if self.reaction_pending {
            return;
        }
        let id = self.id;
        let Some(receiver) = self
            .center
            .update(cx, |center, cx| center.react(id, message_id, glyph, cx))
        else {
            return;
        };
        self.reaction_pending = true;
        self.reaction_failed = false;
        self.set_reaction_active(true, cx);
        cx.notify();
        let message_id = message_id.to_owned();
        let glyph = glyph.to_owned();
        cx.spawn(async move |this, cx| {
            let outcome = receiver.await;
            let _ = this.update(cx, |this, cx| {
                this.reaction_pending = false;
                this.reaction_failed = !matches!(outcome, Ok(Ok(())));
                if !this.reaction_failed {
                    this.close_reaction_menu(cx);
                    this.center.update(cx, |center, cx| {
                        center.finish_reaction(id, &message_id, &glyph, cx)
                    });
                }
                this.set_reaction_active(this.reaction_menu_open, cx);
                cx.notify();
            });
        })
        .detach();
    }

    fn reply_input(&self, sending: bool, window: &Window, cx: &mut Context<Self>) -> Stateful<Div> {
        let focused = self.input.focus_handle(cx).contains_focused(window, cx);
        keep_clicks_in_toast(h_flex().id("toast-reply-field"))
            .debug_selector(|| "toast/reply-field".into())
            .flex_1()
            .min_w(px(70.))
            .h(px(ACTION_BUTTON))
            .px(px(8.))
            .items_center()
            .rounded(px(8.))
            .bg(theme::surface())
            .border_1()
            .border_color(if focused {
                theme::accent()
            } else {
                theme::border()
            })
            .text_size(px(12.5))
            .cursor_text()
            .when(!sending, |input| {
                input.capture_any_mouse_down(cx.listener(
                    |this, event: &MouseDownEvent, window, cx| {
                        if event.button == MouseButton::Left {
                            this.activate_reply(window, cx);
                        }
                    },
                ))
            })
            .child(
                Textarea::new(&self.input)
                    .h(px(ACTION_BUTTON - 2.))
                    .line_box_height(px(20.))
                    .appearance(false)
                    .bordered(false)
                    .disabled(sending),
            )
    }

    fn reply_row(&self, model: &ToastModel, window: &Window, cx: &mut Context<Self>) -> Div {
        let id = self.id;
        let mention = model.mentions_me;
        let sending = model.reply == ReplyState::Sending;
        let center = self.center.clone();
        h_flex()
            .w_full()
            .gap(px(4.))
            .items_center()
            .justify_end()
            .when(model.reply != ReplyState::Closed, |row| {
                row.child(self.reply_input(sending, window, cx))
            })
            .child(
                flat_button(
                    "toast-mark-read",
                    tr("notify.mark_read"),
                    "done",
                    false,
                    mention,
                )
                .rounded_full()
                .debug_selector(|| "toast/mark-read".into())
                .tooltip(|window, cx| Tooltip::new(tr("notify.mark_read")).build(window, cx))
                .on_click(move |_, _, cx| {
                    cx.stop_propagation();
                    center.update(cx, |center, cx| center.mark_read(id, cx));
                }),
            )
            .child(
                flat_button("toast-reply", tr("notify.reply"), "reply", true, mention)
                    .rounded_full()
                    .debug_selector(|| "toast/reply".into())
                    .when(sending, |button| button.opacity(0.5))
                    .tooltip(move |window, cx| {
                        Tooltip::new(tr(if sending {
                            "common.sending"
                        } else {
                            "notify.reply"
                        }))
                        .build(window, cx)
                    })
                    .on_click(cx.listener(move |this, _, window, cx| {
                        cx.stop_propagation();
                        if !sending {
                            this.submit_or_focus_reply(window, cx);
                        }
                    })),
            )
    }

    fn confirmation(&self, model: &ToastModel, cx: &mut Context<Self>) -> Div {
        let sent = model.reply == ReplyState::Sent;
        let label = if sent {
            tr_with("notify.sent_to", &[("name", &target_name(model))])
        } else {
            tr("notify.could_not_send")
        };
        let (icon_name, tone) = if sent {
            ("check_circle", theme::green())
        } else {
            ("error", theme::red_soft())
        };
        h_flex()
            .size_full()
            .gap(px(10.))
            .items_center()
            .child(symbol(icon_name, 22., tone))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_size(theme::text_body())
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme::text())
                    .child(label),
            )
            .when(sent, |row| {
                row.child(
                    div()
                        .text_size(theme::text_small())
                        .text_color(theme::text_muted())
                        .child(model.time.clone()),
                )
            })
            .when(!sent, |row| {
                row.child(
                    flat_button("toast-retry", tr("common.retry"), "reply", true, false).on_click(
                        cx.listener(|this, _, _, cx| {
                            cx.stop_propagation();
                            this.retry(cx);
                        }),
                    ),
                )
            })
    }
}

fn target_name(model: &ToastModel) -> String {
    match &model.kind {
        ChatKind::Group { .. } => model.chat_title.clone(),
        _ => model.sender_name.clone(),
    }
}

impl Render for ToastView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let id = self.id;
        let (model, preview_on) = {
            let center = self.center.read(cx);
            (
                center.model(id).cloned(),
                center.settings().account.show_preview,
            )
        };
        let Some(model) = model else {
            return div().size_full().bg(theme::popup()).into_any_element();
        };
        let text = describe(&model, preview_on);
        let narration = model
            .agent
            .as_ref()
            .map_or_else(|| text.narration(), |agent| agent.title.clone());
        if narration != self.last_title {
            if !self.embedded {
                window.set_window_title(&narration);
            }
            self.last_title = narration;
        }
        let mention = model.mentions_me;
        let fill = if mention {
            theme::toast_mention_fill()
        } else {
            theme::popup()
        };
        let hovered = model.hovered;
        let content = match model.reply {
            _ if model.agent.is_some() => {
                let agent = model.agent.as_ref().expect("checked above");
                agent_toast_content(&self.center, id, agent, hovered)
            }
            ReplyState::Sent | ReplyState::Failed => self.confirmation(&model, cx),
            ReplyState::Closed | ReplyState::Open | ReplyState::Sending => {
                let reaction_trigger = (show_reply_controls(&model)
                    && model.reply != ReplyState::Sending)
                    .then(|| self.center.read(cx).reaction_source(&model, cx))
                    .flatten()
                    .map(|source| {
                        let mut glyphs = source.read(cx).quick_reactions();
                        glyphs.truncate(teams_core::DEFAULT_REACTION_SLOTS);
                        glyphs
                    })
                    .filter(|glyphs| !glyphs.is_empty())
                    .map(|glyphs| self.reaction_trigger(&model, glyphs, cx));
                v_flex()
                    .w_full()
                    .gap(px(4.))
                    .child(
                        h_flex()
                            .w_full()
                            .gap(px(AVATAR_GAP))
                            .items_start()
                            .child(self.avatar(&model, fill, cx))
                            .child(self.body(&model, &text, reaction_trigger, cx)),
                    )
                    .when(show_reply_controls(&model), |content| {
                        content.child(self.reply_row(&model, window, cx))
                    })
            }
        };
        let center = self.center.clone();
        div()
            .id(("toast", id))
            .track_focus(&self.focus_handle)
            .relative()
            .size_full()
            .opacity(model.opacity(Instant::now()))
            .rounded(toast_radius(window))
            .bg(fill)
            .overflow_hidden()
            .cursor_pointer()
            .on_hover(cx.listener(|this, hovered: &bool, _, cx| {
                if !*hovered {
                    this.close_reaction_menu(cx);
                }
                this.center
                    .update(cx, |center, cx| center.set_hover(this.id, *hovered, cx));
            }))
            .on_click(move |_, _, cx| {
                center.update(cx, |center, cx| center.activate(id, cx));
            })
            .capture_action(cx.listener(
                |this, _: &gpui_kit::component::input::Escape, window, cx| {
                    if this.close_reaction_menu(cx) {
                        cx.stop_propagation();
                    } else if this.input.focus_handle(cx).contains_focused(window, cx) {
                        this.close_reply(window, cx);
                        cx.stop_propagation();
                    }
                },
            ))
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| {
                if event.keystroke.key == "escape" {
                    let id = this.id;
                    this.center.update(cx, |center, cx| center.dismiss(id, cx));
                }
            }))
            .child(v_flex().size_full().p(px(TOAST_PADDING)).child(content))
            .into_any_element()
    }
}

pub struct PillView {
    center: Entity<NotificationCenter>,
    _subscription: Subscription,
}

impl PillView {
    pub fn new(center: Entity<NotificationCenter>, cx: &mut Context<Self>) -> Self {
        let subscription = cx.observe(&center, |_, _, cx| cx.notify());
        PillView {
            center,
            _subscription: subscription,
        }
    }
}

impl Render for PillView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (queued, opacity) = {
            let center = self.center.read(cx);
            (center.queued_count(), center.stack_opacity())
        };
        let center = self.center.clone();
        h_flex()
            .id("toast-hide-all")
            .size_full()
            .gap(px(6.))
            .items_center()
            .justify_center()
            .opacity(opacity)
            .rounded(toast_radius(window))
            .bg(theme::popup())
            .cursor_pointer()
            .hover(|bar| bar.bg(theme::popup_hover()))
            .text_size(theme::text_small())
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(theme::text_soft())
            .child(tr("notify.hide_all"))
            .when(queued > 0, |bar| {
                bar.child(div().text_color(theme::text_muted()).child(tr_with(
                    "notify.more_waiting",
                    &[("count", &queued.to_string())],
                )))
            })
            .on_click(move |_, _, cx| {
                center.update(cx, |center, cx| center.hide_all(cx));
            })
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::rc::Rc;

    use gpui_kit::component::input::{Textarea, TextareaState};
    use gpui_kit::{
        AppContext as _, Context, Entity, Focusable as _, InteractiveElement as _, IntoElement,
        Modifiers, ParentElement as _, Render, StatefulInteractiveElement as _, Styled as _,
        TestAppContext, Window, div, point, px,
    };

    use super::keep_clicks_in_toast;

    struct ToastHarness {
        input: Entity<TextareaState>,
        card_clicks: Rc<Cell<usize>>,
    }

    impl Render for ToastHarness {
        fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
            let card_clicks = self.card_clicks.clone();
            div()
                .id("toast-card")
                .size_full()
                .on_click(move |_, _, _| card_clicks.set(card_clicks.get() + 1))
                .child(
                    keep_clicks_in_toast(div().id("toast-reply-field"))
                        .w(px(300.))
                        .child(Textarea::new(&self.input)),
                )
        }
    }

    #[gpui_kit::test]
    fn clicking_the_reply_input_does_not_open_the_chat(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let card_clicks = Rc::new(Cell::new(0));
        let (harness, window_cx) = cx.add_window_view({
            let card_clicks = card_clicks.clone();
            move |window, cx| ToastHarness {
                input: cx.new(|cx| TextareaState::new(window, cx).auto_grow(1, 1)),
                card_clicks,
            }
        });
        window_cx.update(|window, cx| window.draw(cx).clear(cx));
        window_cx.simulate_click(point(px(20.), px(12.)), Modifiers::default());
        assert_eq!(card_clicks.get(), 0);
        let focused = window_cx.update(|window, cx| {
            let input = harness.read(cx).input.clone();
            input.focus_handle(cx).contains_focused(window, cx)
        });
        assert!(focused);
        window_cx.simulate_click(point(px(20.), px(200.)), Modifiers::default());
        assert_eq!(card_clicks.get(), 1);
    }
}
