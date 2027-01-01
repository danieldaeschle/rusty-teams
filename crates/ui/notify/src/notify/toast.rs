use std::ops::Range;
use std::time::Instant;

use app_ui_kit::image_memory::bounded;
use app_ui_kit::render::paint_inline_image;
use app_ui_kit::spoken::{
    SpokenControl as _, announcement, joined, read_heading, read_news, read_text,
};
use gpui_kit::component::{
    h_flex,
    input::{InputEvent, Textarea, TextareaState},
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::agent_toast::agent_toast_content;
use super::center::NotificationCenter;
use super::layout::{
    ACTION_BUTTON, AVATAR_GAP, AVATAR_SIZE, PREVIEW_MAX_LINES, PREVIEW_SIZE, SEND_BUTTON,
    TOAST_PADDING,
};
use super::platform;
use super::ring_view::toast_radius;
use super::rules::{ChatKind, ToastSize};
use super::stack::{ReplyState, ToastModel, ToastReaction};
use super::text::{DrawnPreview, PICTURE_ROOM, ToastText, describe};
use crate::active_locale::follow_placeholder;
use crate::app_state::AppState;
use crate::data::Directory;
use crate::emoticons;
use crate::i18n::{tr, tr_with};
use crate::rows::reaction_text;
use crate::sidebar_model::{AvatarSpec, Face};
use crate::theme::{self, ElevatedSurface as _};
use crate::views::avatar::{spec_avatar, with_presence};
use crate::views::shortcuts::display_keys;
use crate::views::submitted_text::submitted_text;
use crate::views::widgets::symbol;

const CLOSE_SIZE: f32 = 28.;
const REACTION_SIZE: f32 = 32.;
const REACTION_EMOJI: f32 = 20.;
const SENT_REACTION: f32 = 48.;
pub const REACTION_BUTTON_TAG: &str = "toast-reaction-button";
pub const REACTION_BAR_TAG: &str = "toast-reaction-bar";
pub const REPLY_BUTTON_TAG: &str = "toast-reply";
pub const TOAST_CLOSE_TAG: &str = "toast-close";

pub struct ToastView {
    center: Entity<NotificationCenter>,
    id: u64,
    input: Entity<TextareaState>,
    focus_handle: FocusHandle,
    last_title: String,
    /// Drawn inside the main window: no window title or activation of its own.
    embedded: bool,
    reaction_button_hovered: bool,
    reaction_bar_hovered: bool,
    /// A press keeps the bar open until one more reaction than these is sent.
    reaction_bar_pressed: Option<usize>,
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
            cx.observe(&center, |_, _, cx| cx.notify()),
            follow_placeholder(&input, || tr("notify.reply_placeholder"), window, cx),
        ];
        ToastView {
            center,
            id,
            input,
            focus_handle: cx.focus_handle(),
            last_title: String::new(),
            embedded: false,
            reaction_button_hovered: false,
            reaction_bar_hovered: false,
            reaction_bar_pressed: None,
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
        self.input
            .update(cx, |state, cx| state.set_value("", window, cx));
        let id = self.id;
        self.center
            .update(cx, |center, cx| center.submit_reply(id, text, cx));
        self.leave_field(window, cx);
    }

    /// The card keeps its keys, such as Escape, after its field is gone.
    fn leave_field(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        window.focus(&self.focus_handle, cx);
        self.reaction_bar_pressed = None;
        #[cfg(target_os = "linux")]
        self.center.read(cx).keyboard.give_back(window);
    }

    fn open_reply(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let id = self.id;
        let draft = self
            .center
            .update(cx, |center, cx| center.open_reply(id, cx));
        if !self.embedded
            && let Some(native) = platform::native_handle(window)
        {
            platform::set_activatable(native, true);
        }
        #[cfg(target_os = "linux")]
        if !self.embedded {
            self.center.read(cx).keyboard.take(window);
        }
        let input = self.input.clone();
        cx.defer_in(window, move |_, window, cx| {
            input.update(cx, |state, cx| {
                if let Some(draft) = draft.filter(|draft| !draft.is_empty()) {
                    state.set_value(&draft, window, cx);
                }
                state.focus(window, cx);
            });
        });
    }

    fn close_reply(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.input
            .update(cx, |state, cx| state.set_value("", window, cx));
        let id = self.id;
        self.center
            .update(cx, |center, cx| center.close_reply(id, cx));
        self.leave_field(window, cx);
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
        .button_named(label.clone())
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
        .child(label)
}

/// The button that is drawn needs the mouse over the card.
fn spoken_close_button(id: u64, center: Entity<NotificationCenter>) -> Stateful<Div> {
    div()
        .id("toast-spoken-close")
        .absolute()
        .size(px(1.))
        .button_named(tr("common.close"))
        .on_a11y_action(AccessibleAction::Click, move |_, _, cx| {
            center.update(cx, |center, cx| center.dismiss(id, cx));
        })
}

/// The same words from the next message are news again.
fn toast_news(model: &ToastModel, text: &ToastText) -> impl IntoElement {
    let words = match &model.agent {
        Some(agent) => vec![
            agent.title.clone(),
            agent.header.clone(),
            agent.body.clone(),
        ],
        None => vec![
            text.title.clone(),
            text.subtitle.clone(),
            when_several(model),
            when_mentioned(model),
            text.preview.clone(),
        ],
    };
    announcement(("toast-news", model.count as usize), joined(words))
}

fn reaction_news(model: &ToastModel) -> Option<impl IntoElement> {
    let sent = &model.sent_reactions;
    (sent.count > 0).then(|| announcement(("toast-reaction-sent", sent.count), sent.words.clone()))
}

fn when_several(model: &ToastModel) -> String {
    match model.count {
        0 | 1 => String::new(),
        count => tr_with("notify.new_count", &[("count", &count.to_string())]),
    }
}

/// The card of a message whose reply failed shows the failure and not the message, again.
fn shows_old_message(model: &ToastModel) -> bool {
    model.reply_origin.is_some() && model.reply != ReplyState::Closed
}

fn when_mentioned(model: &ToastModel) -> String {
    match model.mentions_me {
        true => tr("notify.mention"),
        false => String::new(),
    }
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

fn highlighted_preview(preview: DrawnPreview, mention: bool, lines: usize) -> AnyElement {
    let DrawnPreview {
        text,
        images,
        mentions,
    } = preview;
    let mut styled = StyledText::new(text.clone());
    if mention {
        let style = HighlightStyle {
            color: Some(theme::accent_soft()),
            font_weight: Some(FontWeight::SEMIBOLD),
            ..Default::default()
        };
        let highlights: Vec<_> = mentions.into_iter().map(|range| (range, style)).collect();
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
        .line_clamp(lines)
        .text_ellipsis()
        .child(styled)
        .child(pictures)
        .into_any_element()
}

fn side_chip(label: String, mention: bool) -> Stateful<Div> {
    read_text("toast-side-chip", label)
        .h(px(20.))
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
        .text_size(theme::text_caption())
        .line_height(px(20.))
        .font_weight(FontWeight::SEMIBOLD)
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

    fn reactions_to_offer(
        &self,
        model: &ToastModel,
        cx: &App,
    ) -> Option<(Entity<AppState>, Vec<String>)> {
        let source = self.center.read(cx).reaction_source(model, cx)?;
        let mut glyphs = source.read(cx).quick_reactions();
        glyphs.truncate(teams_core::DEFAULT_REACTION_SLOTS);
        (!glyphs.is_empty()).then_some((source, glyphs))
    }

    fn pressed_reactions_open(&self, model: &ToastModel) -> bool {
        self.reaction_bar_pressed == Some(model.sent_reactions.count)
    }

    fn shows_reactions(&self, model: &ToastModel) -> bool {
        self.reaction_button_hovered
            || self.reaction_bar_hovered
            || self.pressed_reactions_open(model)
    }

    /// The button that is drawn needs the mouse over the card.
    fn spoken_reaction_button(
        &self,
        model: &ToastModel,
        cx: &mut Context<Self>,
    ) -> Option<Stateful<Div>> {
        self.reactions_to_offer(model, cx)?;
        let open = self.shows_reactions(model);
        let sent = model.sent_reactions.count;
        let view = cx.entity();
        let button = div()
            .id("toast-spoken-reactions")
            .absolute()
            .size(px(1.))
            .button_named(tr("reactions.choose_emoji"))
            .on_a11y_action(AccessibleAction::Click, move |_, _, cx| {
                view.update(cx, |this, cx| {
                    this.reaction_button_hovered = false;
                    this.reaction_bar_pressed = (!open).then_some(sent);
                    this.request_reaction_pictures(cx);
                    cx.notify();
                });
            });
        Some(button)
    }

    fn reaction_control(&self, model: &ToastModel, cx: &mut Context<Self>) -> Option<Div> {
        let (source, glyphs) = self.reactions_to_offer(model, cx)?;
        let open = self.shows_reactions(model);
        let button = div()
            .id(REACTION_BUTTON_TAG)
            .debug_selector(|| REACTION_BUTTON_TAG.into())
            .size(px(CLOSE_SIZE))
            .flex()
            .items_center()
            .justify_center()
            .rounded_full()
            .cursor_pointer()
            .when(open, |button| button.bg(theme::border_strong()))
            .child(symbol("mood", 18., theme::text()))
            .on_hover(cx.listener(|this, hovered, _, cx| {
                this.reaction_button_hovered = *hovered;
                if *hovered {
                    this.request_reaction_pictures(cx);
                }
                cx.notify();
            }))
            .on_click(|_, _, cx| cx.stop_propagation());
        let bar = open.then(|| self.reaction_bar(model, glyphs, &source, cx));
        Some(div().relative().flex_none().child(button).children(bar))
    }

    fn request_reaction_pictures(&self, cx: &mut Context<Self>) {
        let center = self.center.read(cx);
        let source = (center.model(self.id)).and_then(|model| center.reaction_source(model, cx));
        if let Some(source) = source {
            source.update(cx, |state, cx| {
                let glyphs = state.quick_reactions();
                state.request_custom_emoji_images(&glyphs, cx);
            });
        }
    }

    /// Starts at the button, without a gap: the pointer must not leave both on its way down.
    fn reaction_bar(
        &self,
        model: &ToastModel,
        glyphs: Vec<String>,
        source: &Entity<AppState>,
        cx: &mut Context<Self>,
    ) -> Deferred {
        let id = self.id;
        let busy = model.reaction == ToastReaction::Sending;
        let directory = &source.read(cx).directory;
        let buttons = glyphs.into_iter().enumerate().map(|(index, glyph)| {
            let center = self.center.clone();
            div()
                .id(("toast-reaction", index))
                .button_named(reaction_text(&glyph))
                .size(px(REACTION_SIZE))
                .flex()
                .items_center()
                .justify_center()
                .rounded(px(6.))
                .when(busy, |button| button.opacity(0.5))
                .when(!busy, |button| {
                    button
                        .cursor_pointer()
                        .hover(|button| button.bg(theme::popup_hover()))
                })
                .child(reaction_picture(&glyph, REACTION_EMOJI, directory))
                .on_press(move |_, _, cx| {
                    cx.stop_propagation();
                    center.update(cx, |center, cx| center.react(id, glyph.clone(), cx));
                })
        });
        let failed = (model.reaction == ToastReaction::Failed).then(|| {
            read_news("toast-reaction-failed", tr("calls.notice.reaction_failed"))
                .px(px(6.))
                .pb(px(2.))
                .text_size(theme::text_caption())
                .text_color(theme::red_soft())
        });
        let bar = v_flex()
            .debug_selector(|| REACTION_BAR_TAG.into())
            .p(px(4.))
            .rounded(px(8.))
            .flyout_surface()
            .child(h_flex().gap(px(2.)).children(buttons))
            .children(failed);
        deferred(
            keep_clicks_in_toast(div().id("toast-reactions"))
                .absolute()
                .right_0()
                .top(px(match self.center.read(cx).settings().size {
                    ToastSize::Comfy => CLOSE_SIZE - 2.,
                    // The window ends right below the bar.
                    ToastSize::Compact => CLOSE_SIZE - 10.,
                }))
                .pt(px(4.))
                .on_hover(cx.listener(|this, hovered, _, cx| {
                    this.reaction_bar_hovered = *hovered;
                    cx.notify();
                }))
                .child(bar),
        )
        .with_priority(1)
    }

    fn sent_reaction(&self, model: &ToastModel, glyph: Option<&str>, cx: &App) -> Div {
        let source = self.center.read(cx).reaction_source(model, cx);
        let picture = source.zip(glyph).map(|(source, glyph)| {
            reaction_picture(glyph, SENT_REACTION, &source.read(cx).directory)
        });
        div()
            .size_full()
            .flex()
            .items_center()
            .justify_center()
            .children(picture)
    }

    fn side_slot(&self, model: &ToastModel, hovered: bool, cx: &mut Context<Self>) -> AnyElement {
        let id = self.id;
        if hovered || self.pressed_reactions_open(model) {
            let center = self.center.clone();
            let close = div()
                .id(TOAST_CLOSE_TAG)
                .debug_selector(|| TOAST_CLOSE_TAG.into())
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
                });
            return h_flex()
                .gap(px(4.))
                .children(self.reaction_control(model, cx))
                .child(close)
                .into_any_element();
        }
        if model.mentions_me {
            return side_chip(tr("notify.mention"), true).into_any_element();
        }
        if model.count > 1 {
            return side_chip(when_several(model), false).into_any_element();
        }
        read_text("toast-time", model.time.clone())
            .text_size(theme::text_small())
            .text_color(theme::text_muted())
            .into_any_element()
    }

    fn title_row(
        &self,
        model: &ToastModel,
        text: &ToastText,
        hovered: bool,
        cx: &mut Context<Self>,
    ) -> Div {
        h_flex()
            .w_full()
            .h(px(20.))
            .gap(px(8.))
            .items_center()
            .justify_between()
            .child(
                read_heading("toast-title", text.title.clone())
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_size(theme::text_body())
                    .line_height(px(20.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme::text()),
            )
            .child(div().flex_none().child(self.side_slot(model, hovered, cx)))
    }

    fn preview(
        &self,
        model: &ToastModel,
        text: &ToastText,
        lines: usize,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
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
            highlighted_preview(preview, model.mentions_me, lines)
        };
        div()
            .id("toast-preview")
            .when(!text.preview.is_empty(), |drawn| {
                drawn.text_reading(text.preview.clone())
            })
            .child(preview)
    }

    fn body(
        &self,
        model: &ToastModel,
        text: &ToastText,
        hovered: bool,
        cx: &mut Context<Self>,
    ) -> Div {
        let subtitle_icon = match &model.kind {
            ChatKind::Group { .. } => Some("group"),
            ChatKind::Channel { .. } => Some("tag"),
            ChatKind::Direct => None,
        };
        let preview = self.preview(model, text, PREVIEW_MAX_LINES, cx);
        v_flex()
            .flex_1()
            .min_w_0()
            .gap(px(2.))
            .child(self.title_row(model, text, hovered, cx))
            .child(
                h_flex()
                    .gap(px(4.))
                    .items_center()
                    .h(px(16.))
                    .text_size(theme::text_small())
                    .text_color(theme::text_muted())
                    .children(subtitle_icon.map(|name| symbol(name, 14., theme::text_muted())))
                    .child(read_text("toast-subtitle", text.subtitle.clone()).truncate()),
            )
            .child(preview)
    }

    /// As in Teams: the name, then one line of text with the reply button beside it.
    fn compact_body(
        &self,
        model: &ToastModel,
        text: &ToastText,
        hovered: bool,
        cx: &mut Context<Self>,
    ) -> Div {
        v_flex()
            .flex_1()
            .min_w_0()
            .gap(px(4.))
            .child(self.title_row(model, text, hovered, cx))
            .child(
                h_flex()
                    .w_full()
                    .h(px(ACTION_BUTTON))
                    .gap(px(8.))
                    .items_center()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(self.preview(model, text, 1, cx)),
                    )
                    .when(model.has_message_buttons(), |row| {
                        row.child(self.reply_button(model.mentions_me, cx).flex_none())
                    }),
            )
    }

    fn reply_button(&self, mention: bool, cx: &mut Context<Self>) -> Stateful<Div> {
        let view = cx.entity();
        flat_button(REPLY_BUTTON_TAG, tr("notify.reply"), "reply", true, mention)
            .debug_selector(|| REPLY_BUTTON_TAG.into())
            .on_click(cx.listener(|this, _, window, cx| {
                cx.stop_propagation();
                this.open_reply(window, cx);
            }))
            .on_a11y_action(AccessibleAction::Click, move |_, window, cx| {
                // Unlike a click, a press leaves the keyboard in the window it was in.
                window.activate_window();
                view.update(cx, |this, cx| this.open_reply(window, cx));
            })
    }

    fn action_row(&self, mention: bool, cx: &mut Context<Self>) -> Div {
        let id = self.id;
        let center = self.center.clone();
        h_flex()
            .w_full()
            .mt(px(4.))
            .gap(px(4.))
            .justify_end()
            .child(
                flat_button(
                    "toast-mark-read",
                    tr("notify.mark_read"),
                    "done",
                    false,
                    mention,
                )
                .on_press(move |_, _, cx| {
                    cx.stop_propagation();
                    center.update(cx, |center, cx| center.mark_read(id, cx));
                }),
            )
            .child(self.reply_button(mention, cx))
    }

    fn reply_field(
        &self,
        model: &ToastModel,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let name = joined([tr("notify.reply"), target_name(model)]);
        let focused = self.input.focus_handle(cx).contains_focused(window, cx);
        let empty = self.input.read(cx).value().trim().is_empty();
        let send = div()
            .id("toast-send")
            .button_named(tr("common.send"))
            .size(px(SEND_BUTTON))
            .flex_none()
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(8.))
            .child(symbol("send", 20., theme::text()))
            .when(empty, |button| button.opacity(0.4).on_press_nothing())
            .when(!empty, |button| {
                button
                    .cursor_pointer()
                    .hover(|button| button.bg(theme::popup_hover()))
                    .on_press(cx.listener(|this, _, window, cx| {
                        cx.stop_propagation();
                        this.submit(window, cx);
                    }))
            });
        let hint = |keys: String, action: String| {
            h_flex()
                .gap(px(4.))
                .child(div().text_color(theme::text_soft()).child(keys))
                .child(action)
        };
        keep_clicks_in_toast(v_flex().id("toast-reply-field"))
            .w_full()
            .mt(px(8.))
            .gap(px(4.))
            .child(
                h_flex()
                    .w_full()
                    .items_end()
                    .gap(px(6.))
                    .py(px(6.))
                    .pl(px(12.))
                    .pr(px(6.))
                    .rounded(px(10.))
                    .bg(theme::surface())
                    .border_1()
                    .border_color(if focused {
                        theme::accent()
                    } else {
                        theme::border_strong()
                    })
                    .child(
                        div().flex_1().min_w_0().child(
                            Textarea::new(&self.input)
                                .appearance(false)
                                .bordered(false)
                                .aria_label(name),
                        ),
                    )
                    .child(send),
            )
            .child(
                h_flex()
                    .h(px(16.))
                    .gap(px(12.))
                    .justify_end()
                    .text_size(theme::text_caption())
                    .text_color(theme::text_muted())
                    .child(hint(display_keys("enter"), tr("notify.hint_send")))
                    .child(hint(
                        display_keys("shift-enter"),
                        tr("notify.hint_new_line"),
                    ))
                    .child(hint(display_keys("escape"), tr("notify.hint_close"))),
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
                read_news(("toast-reply-state", model.reply_failures), label)
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_size(theme::text_body())
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme::text()),
            )
            .when(sent, |row| {
                row.child(
                    read_text("toast-sent-time", model.time.clone())
                        .text_size(theme::text_small())
                        .text_color(theme::text_muted()),
                )
            })
            .when(!sent, |row| {
                row.child(
                    flat_button("toast-retry", tr("common.retry"), "reply", true, false).on_press(
                        cx.listener(|this, _, _, cx| {
                            cx.stop_propagation();
                            this.retry(cx);
                        }),
                    ),
                )
            })
    }
}

/// An org emoji by its picture, else the emoji of the app.
fn reaction_picture(glyph: &str, size: f32, directory: &Directory) -> AnyElement {
    let Some(emoji) = chatsvc::custom_emoji(glyph) else {
        return emoticons::picture(glyph, size).into_any_element();
    };
    match directory.image(&emoji.image_url()) {
        Some(image) => img(bounded(image.path.clone()))
            .size(px(size))
            .object_fit(ObjectFit::Contain)
            .into_any_element(),
        None => div()
            .w(px(size))
            .truncate()
            .text_size(theme::text_caption())
            .child(emoji.name.to_owned())
            .into_any_element(),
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
        let (model, preview_on, size) = {
            let center = self.center.read(cx);
            let model = center.model(id).cloned();
            let preview_on = (model.as_ref()).is_some_and(|model| center.previews(model, cx));
            (model, preview_on, center.settings().size)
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
        let agent = model.agent.as_ref();
        let group_name = agent.map_or_else(|| text.title.clone(), |agent| agent.title.clone());
        let mention = model.mentions_me;
        let fill = if mention {
            theme::toast_mention_fill()
        } else {
            theme::popup()
        };
        let hovered = model.hovered;
        let sent_reaction = match &model.reaction {
            ToastReaction::Sent(glyph) => Some(glyph.as_str()),
            _ => None,
        };
        let content = match model.reply {
            _ if sent_reaction.is_some() => self.sent_reaction(&model, sent_reaction, cx),
            _ if model.agent.is_some() => {
                let agent = model.agent.as_ref().expect("checked above");
                agent_toast_content(&self.center, id, agent, hovered)
            }
            ReplyState::Sent | ReplyState::Failed => self.confirmation(&model, cx),
            ReplyState::Open => v_flex()
                .w_full()
                .child(
                    h_flex()
                        .w_full()
                        .gap(px(AVATAR_GAP))
                        .items_start()
                        .child(self.avatar(&model, fill, cx))
                        .child(self.body(&model, &text, true, cx)),
                )
                .child(self.reply_field(&model, window, cx)),
            ReplyState::Closed if size == ToastSize::Compact => h_flex()
                .w_full()
                .gap(px(AVATAR_GAP))
                .items_center()
                .child(self.avatar(&model, fill, cx))
                .child(self.compact_body(&model, &text, hovered, cx)),
            ReplyState::Closed => v_flex()
                .w_full()
                .child(
                    h_flex()
                        .w_full()
                        .gap(px(AVATAR_GAP))
                        .items_start()
                        .child(self.avatar(&model, fill, cx))
                        .child(self.body(&model, &text, hovered, cx)),
                )
                .when(model.has_message_buttons(), |content| {
                    content.child(self.action_row(mention, cx))
                }),
        };
        let is_message =
            sent_reaction.is_none() && matches!(model.reply, ReplyState::Open | ReplyState::Closed);
        let spoken_reaction_button = is_message
            .then(|| self.spoken_reaction_button(&model, cx))
            .flatten();
        let center = self.center.clone();
        let hover_center = self.center.clone();
        div()
            .id(("toast", id))
            .group_named(group_name)
            .track_focus(&self.focus_handle)
            .relative()
            .size_full()
            .opacity(model.opacity(Instant::now()))
            .rounded(toast_radius(window))
            .bg(fill)
            .overflow_hidden()
            .cursor_pointer()
            .on_hover(move |is_hovered, _, cx| {
                hover_center.update(cx, |center, cx| center.set_hover(id, *is_hovered, cx));
            })
            .on_press(move |_, _, cx| {
                center.update(cx, |center, cx| center.activate(id, cx));
            })
            .capture_action(cx.listener(
                |this, _: &gpui_kit::component::input::Escape, window, cx| {
                    this.close_reply(window, cx);
                    cx.stop_propagation();
                },
            ))
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| {
                if event.keystroke.key == "escape" {
                    let id = this.id;
                    this.center.update(cx, |center, cx| center.dismiss(id, cx));
                }
            }))
            .when(!shows_old_message(&model), |card| {
                card.child(toast_news(&model, &text))
            })
            .children(reaction_news(&model))
            .child(div().size_full().p(px(TOAST_PADDING)).child(content))
            .children(spoken_reaction_button)
            .child(spoken_close_button(id, self.center.clone()))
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
        let waiting = tr_with("notify.more_waiting", &[("count", &queued.to_string())]);
        let waiting = (queued > 0).then_some(waiting);
        h_flex()
            .id("toast-hide-all")
            .button_named(joined([
                tr("notify.hide_all"),
                waiting.clone().unwrap_or_default(),
            ]))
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
            .children(waiting.map(|waiting| div().text_color(theme::text_muted()).child(waiting)))
            .on_press(move |_, _, cx| {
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

    use super::{NotificationCenter, ToastView, keep_clicks_in_toast};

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
    fn the_reply_field_follows_the_language_and_keeps_its_text(cx: &mut TestAppContext) {
        use std::sync::Arc;

        use app_base::ui_locale::LocalePreference;
        use store::Store;

        use crate::activity_center::ActivityCenter;
        use crate::app_state::{AppState, Mode};

        let _guard = crate::i18n::locale_test_lock();
        cx.update(gpui_kit::init);
        let store = Arc::new(Store::open_in_memory().unwrap());
        let window = cx.add_empty_window();
        let toast = window.update(|window, cx| {
            let mode = Mode {
                demo: true,
                ..Default::default()
            };
            let app = cx.new(|_| AppState::new(store.clone(), mode));
            let activity = cx.new(|cx| ActivityCenter::new(app.clone(), window, cx));
            let center = cx.new(|cx| NotificationCenter::new(app, activity, window, cx));
            let toast = cx.new(|cx| ToastView::new(center, 1, window, cx));
            let input = toast.read(cx).input.clone();
            input.update(cx, |input, cx| input.set_value("half a reply", window, cx));
            toast
        });
        let mut shown_in = |language| {
            window.update(|_, cx| {
                crate::active_locale::set_preference(LocalePreference::Fixed(language), &store, cx)
            });
            window.update(|_, cx| {
                let input = toast.read(cx).input.read(cx);
                assert_eq!(input.value().as_ref(), "half a reply");
                input.presentation().placeholder().to_string()
            })
        };
        assert_eq!(shown_in("de"), "Antworten ...");
        assert_eq!(shown_in("en"), "Reply ...");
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
