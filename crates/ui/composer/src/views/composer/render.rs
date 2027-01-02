use super::menu_keys::MenuKey;
use super::*;
use app_ui_kit::spoken::{SpokenControl as _, joined, read_news};

use app_ui_kit::render::elements::emoji_text;
use app_ui_kit::render::hooks::open_link;

use super::BUTTON_ICON_SCALE;
use super::COMPOSER_ACTIONS_TAG;
use super::COMPOSER_BOX_TAG;
use super::COMPOSER_BUTTON_INSET;
use super::COMPOSER_BUTTON_SIZE;
use super::COMPOSER_FORMAT_TAG;
use super::COMPOSER_ICON_SIZE;
use super::COMPOSER_INPUT_TAG;
use super::COMPOSER_SEND_TAG;
use super::COMPOSER_STACKED_ACTIONS_TAG;
use super::LINK_PREVIEW_DEBOUNCE;
use super::SEND_DIVIDER_HEIGHT;
use super::STACKED_ACTIONS_WIDTH;

use super::super::actions::{
    AttachFile, COMPOSER_KEY_CONTEXT, DeleteTable, DeleteTableColumn, DeleteTableRow,
    EditLastMessage, EditLink, InsertTableColumnLeft, InsertTableColumnRight, InsertTableLine,
    InsertTableRowAbove, InsertTableRowBelow, PastePlainText, RemoveTableLine, ScheduleSend,
    SetHeading1, SetHeading2, SetHeading3, SetParagraph, ToggleBold, ToggleBulletedList,
    ToggleCode, ToggleCodeBlock, ToggleFormatBar, ToggleImportant, ToggleItalic,
    ToggleNumberedList, ToggleQuote, ToggleStrike, ToggleSubscript, ToggleSuperscript,
    ToggleUnderline,
};
use super::super::attachment_tray::{
    AccessAction, AltButton, Destination, ItemKind, PreviewImage, inline_preview, render_tray,
};
use super::super::format_toolbar::{self};
use super::super::link_preview::{draft_link, link_preview_card, meeting_join_chip};
use super::super::shortcuts::{
    ScrollMessagesPageDown, ScrollMessagesPageUp, ScrollMessagesToBottom, ScrollMessagesToTop,
};
use super::super::widgets::{icon, symbol};
use super::alt_text;
use super::code_language::is_code_header_token;
use super::rule::{is_rule_token, render_rule_token};
use super::table::{SelectTableLine, TableKey, TableLineMenu, is_table_token};
use super::toolbar;
use crate::i18n::{platform_keys, tr, tr_with};
use crate::runtime;
use crate::scheduled_rows::scheduled_label;
use crate::theme::{self};
use chrono::Utc;
use gpui_kit::assets::IconName;
use gpui_kit::component::{
    button::{Button, ButtonCustomVariant},
    h_flex,
    input::{
        Backspace, Copy, Cut, Delete, DeleteToNextWordEnd, DeleteToPreviousWordStart, Enter,
        Escape, IndentInline, MoveDown, MoveEnd, MoveHome, MoveLeft, MovePageDown, MovePageUp,
        MoveRight, MoveUp, OutdentInline, Redo, Textarea, Undo,
    },
    popover::Popover,
    tooltip::Tooltip,
    v_flex,
};
use std::rc::Rc;
use teams_core::ImageRef;
use teams_core::{LineKind, LinkPreview, MarkKind, TableEdit};

fn send_divider() -> Div {
    div()
        .flex_none()
        .w(px(1.))
        .h(px(SEND_DIVIDER_HEIGHT))
        .ml(px(COMPOSER_BUTTON_INSET))
        .bg(theme::border())
}

pub(super) fn looks_like_url(text: &str) -> bool {
    ["https://", "http://", "www."]
        .iter()
        .any(|prefix| text.starts_with(prefix))
        && !text.contains(char::is_whitespace)
}

/// Three quotes; more scroll.
const REPLY_STRIPS_MAX_HEIGHT: f32 = 164.;

impl Composer {
    fn copy_or_cut(&mut self, cut: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.side_input_focused(window, cx) || self.link_editor.is_some() {
            return;
        }
        if self.copy_table_line(window, cx) {
            if cut {
                self.clear_table_line(window, cx);
            }
            cx.stop_propagation();
            return;
        }
        let input = if let Some((id, cell)) = self.focused_cell(window, cx) {
            let Some(input) = self.copy_cell_emoji(&id, cell, cx) else {
                return;
            };
            input
        } else if self.copy_selection(cx) {
            self.input.clone()
        } else {
            return;
        };
        if cut {
            input.update(cx, |state, cx| state.replace("", window, cx));
        }
        cx.stop_propagation();
    }

    pub(super) fn update_link_preview(&mut self, cx: &mut Context<Self>) {
        if self.editing.is_some() {
            self.link.reset();
            return;
        }
        let value = self.input.read(cx).value();
        let fallback;
        let draft: &Draft = if self.draft.text() == value.as_ref() {
            &self.draft
        } else {
            fallback = Draft::plain(&value);
            &fallback
        };
        // Every host in `MEETING_HOSTS` contains "teams.", so this skips HTML parsing
        // for text that cannot be a Teams join link. Table cells are not part of the text.
        let has_teams_hint = |text: &str| {
            text.as_bytes()
                .windows(6)
                .any(|window| window.eq_ignore_ascii_case(b"teams."))
        };
        let maybe_meeting = draft.text().contains(teams_core::TABLE_MARK)
            || has_teams_hint(draft.text())
            || draft.marks().iter().any(
                |mark| matches!(&mark.kind, teams_core::MarkKind::Link(url) if has_teams_hint(url)),
            );
        let meeting = maybe_meeting
            .then(|| teams_core::meeting_link_in_html(&draft.to_html()))
            .flatten();
        if let Some(url) = self.link.observe(draft_link(draft), draft.is_blank()) {
            self.fetch_link_preview(url, cx);
        }
        self.link.meeting = meeting;
        self.check_link_access(cx);
        cx.notify();
    }
    pub(super) fn fetch_link_preview(&mut self, url: String, cx: &mut Context<Self>) {
        let (demo, engine) = {
            let state = self.app.read(cx);
            (state.mode.demo, state.engine.clone())
        };
        if demo {
            let preview = crate::demo::link_preview(&url);
            self.finish_link_preview(&url, preview, cx);
            return;
        }
        let Some(engine) = engine else {
            return;
        };
        self.link.lookup = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(LINK_PREVIEW_DEBOUNCE).await;
            let task_url = url.clone();
            let receiver = runtime::spawn(async move { engine.link_preview_for(&task_url).await });
            if let Ok(Ok(preview)) = receiver.await {
                this.update(cx, |this, cx| this.finish_link_preview(&url, preview, cx))
                    .ok();
            }
        }));
    }
    pub(super) fn finish_link_preview(
        &mut self,
        url: &str,
        preview: Option<LinkPreview>,
        cx: &mut Context<Self>,
    ) {
        let image = preview.as_ref().and_then(LinkPreview::image);
        if !self.link.apply(url, preview) {
            return;
        }
        if let Some(image) = image {
            self.app
                .update(cx, |state, cx| state.request_images(vec![image], cx));
        }
        cx.notify();
    }
    /// Teams' own pictures need the sign-in, so they come from the app's picture cache.
    fn picture(&self, id: u64, cx: &App) -> Option<PreviewImage> {
        let picture = self.tray.image(id)?;
        let PreviewImage::Remote(remote) = &picture else {
            return Some(picture);
        };
        if !remote.is_teams_media() {
            return Some(picture);
        }
        let entry = self.app.read(cx).directory.image(&remote.url)?;
        Some(PreviewImage::Sent {
            path: entry.path.clone(),
            dimensions: (entry.size).or(Some((remote.width, remote.height))),
        })
    }

    pub(super) fn load_missing_pictures(&self, cx: &mut Context<Self>) {
        let missing: Vec<_> = self.missing_pictures(cx).collect();
        if !missing.is_empty() {
            self.app
                .update(cx, |state, cx| state.request_images(missing, cx));
        }
    }

    /// Teams' own pictures in the box that are not loaded yet.
    pub(super) fn missing_pictures<'a>(
        &'a self,
        cx: &'a App,
    ) -> impl Iterator<Item = ImageRef> + 'a {
        let directory = &self.app.read(cx).directory;
        self.tray
            .items()
            .iter()
            .filter_map(|item| match &item.kind {
                ItemKind::Remote(remote)
                    if remote.is_teams_media() && directory.image(&remote.url).is_none() =>
                {
                    Some(remote.image_ref())
                }
                _ => None,
            })
    }

    pub(super) fn link_image_pending(&self, cx: &App) -> bool {
        self.link
            .shown()
            .and_then(LinkPreview::image)
            .is_some_and(|image| self.app.read(cx).directory.image(&image.url).is_none())
    }
    pub(super) fn render_meeting_chip(&self) -> Option<Div> {
        let url = self.link.meeting.clone()?;
        Some(
            h_flex()
                .w_full()
                .mb(px(6.))
                .child(meeting_join_chip("composer-meeting-join".to_owned(), url)),
        )
    }
    pub(super) fn render_link_preview(&self, cx: &mut Context<Self>) -> Option<Div> {
        let preview = self.link.shown()?;
        let composer = cx.weak_entity();
        let close: super::super::link_preview::CloseHandler = Rc::new(move |_, cx| {
            composer
                .update(cx, |this, cx| {
                    this.link.dismiss();
                    cx.notify();
                })
                .ok();
        });
        Some(div().w_full().mb(px(6.)).child(link_preview_card(
            preview,
            "composer-link-preview".to_owned(),
            &self.app.read(cx).directory,
            true,
            Some(close),
        )))
    }
    pub(super) fn render_paste_hint(&self) -> Option<Div> {
        self.paste_hint.as_ref()?;
        Some(
            h_flex()
                .mt(px(6.))
                .gap(px(6.))
                .items_center()
                .text_size(theme::text_small())
                .text_color(theme::text_muted())
                .child(tr("composer.render.markdown_formatted"))
                .child(
                    div()
                        .px(px(4.))
                        .py(px(2.))
                        .rounded(px(4.))
                        .bg(theme::surface_raised())
                        .text_size(theme::text_caption())
                        .text_color(theme::text())
                        .child(platform_keys("Ctrl+Z")),
                )
                .child(tr("composer.render.plain_text")),
        )
    }
    pub(super) fn render_edit_strip(&self, cx: &mut Context<Self>) -> Option<Div> {
        let edit = self.editing.as_ref().filter(|_| !self.post_layout())?;
        Some(
            h_flex()
                .w_full()
                .h(px(52.))
                .mb(px(8.))
                .gap(px(12.))
                .items_center()
                .px(px(12.))
                .rounded(px(10.))
                .bg(theme::row_hover())
                .child(match edit.scheduled {
                    Some(_) => {
                        symbol("schedule_send", 14., theme::accent_text()).into_any_element()
                    }
                    None => icon(IconName::Pencil, 14., theme::accent_text()).into_any_element(),
                })
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .child(
                            div()
                                .truncate()
                                .text_size(theme::text_small())
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(theme::accent_text())
                                .child(match edit.scheduled {
                                    Some(send_at) => tr_with(
                                        "composer.render.editing_scheduled",
                                        &[("time", &scheduled_label(send_at, Utc::now()))],
                                    ),
                                    None => tr("composer.render.editing"),
                                }),
                        )
                        .child(
                            div()
                                .truncate()
                                .text_size(theme::text_small())
                                .text_color(theme::text_muted())
                                .child(emoji_text(edit.excerpt.clone())),
                        ),
                )
                .child(
                    div()
                        .id("edit-close")
                        .button_named(tr("common.cancel"))
                        .size(px(28.))
                        .flex_none()
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded(px(7.))
                        .cursor_pointer()
                        .hover(|button| button.bg(theme::row_hover()))
                        .child(icon(IconName::Close, 14., theme::text_muted()))
                        .on_click(cx.listener(|this, _, window, cx| this.cancel_edit(window, cx))),
                ),
        )
    }
    /// One strip for each quoted message.
    pub(super) fn render_reply_strips(&self, cx: &mut Context<Self>) -> Option<Stateful<Div>> {
        if self.replies.is_empty() {
            return None;
        }
        let strips = self.replies.iter().enumerate().map(|(index, reply)| {
            let message_id = reply.message_id.clone();
            h_flex()
                .w_full()
                .h(px(52.))
                .flex_none()
                .gap(px(12.))
                .items_center()
                .px(px(12.))
                .rounded(px(10.))
                .bg(theme::row_hover())
                .child(icon(IconName::Undo2, 14., theme::accent_text()))
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .child(
                            div()
                                .truncate()
                                .text_size(theme::text_small())
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(theme::accent_text())
                                .child(tr_with(
                                    "composer.render.replying_to",
                                    &[("name", reply.author.as_str())],
                                )),
                        )
                        .child(
                            div()
                                .truncate()
                                .text_size(theme::text_small())
                                .text_color(theme::text_muted())
                                .child(emoji_text(reply.excerpt.clone())),
                        ),
                )
                .child(
                    div()
                        .id(("reply-close", index))
                        .button_named(joined([tr("common.remove"), reply.author.clone()]))
                        .size(px(28.))
                        .flex_none()
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded(px(7.))
                        .cursor_pointer()
                        .hover(|button| button.bg(theme::row_hover()))
                        .child(icon(IconName::Close, 14., theme::text_muted()))
                        .on_press(cx.listener(move |this, _, _, cx| {
                            this.retain_replies(|id| id != message_id, cx)
                        })),
                )
        });
        Some(
            v_flex()
                .id("reply-strips")
                .w_full()
                .max_h(px(REPLY_STRIPS_MAX_HEIGHT))
                .mb(px(8.))
                .gap(px(4.))
                .overflow_y_scroll()
                .children(strips),
        )
    }
}

impl Render for Composer {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let focused = self.input.focus_handle(cx).contains_focused(window, cx);
        let can_send = self.can_send(cx);
        let can_attach = self.can_add_attachments(cx);
        let send = div()
            .id("composer-send")
            .button_named(tr("common.send"))
            .aria_disabled(!can_send)
            .debug_selector(|| COMPOSER_SEND_TAG.into())
            .size(px(COMPOSER_BUTTON_SIZE))
            .ml(px(COMPOSER_BUTTON_INSET))
            .flex_none()
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(8.))
            .child(symbol("send", COMPOSER_ICON_SIZE, theme::text()))
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(|this, _, _, cx| this.open_schedule_menu(cx)),
            )
            .when(!can_send, |button| button.opacity(0.4))
            .when(can_send, |button| {
                button
                    .cursor_pointer()
                    .hover(|button| button.bg(theme::popup_hover()))
                    .on_click(cx.listener(|this, _, window, cx| this.submit_current(window, cx)))
            });
        let fun = can_attach.then(|| {
            let picker = self.fun_picker.clone();
            let reset_picker = self.fun_picker.clone();
            let gif_wanted = self.gif_wanted.clone();
            let fun_open = self.fun_open.clone();
            if gif_wanted.get() {
                fun_open.set(true);
            }
            Popover::new("composer-fun-popover")
                .accessibility_label(tr("composer.emoji_gifs_stickers"))
                .anchor(Anchor::BottomRight)
                .offset(px(10.))
                .p_0()
                .trigger(
                    Button::new("composer-fun")
                        .custom(
                            ButtonCustomVariant::new(cx)
                                .hover(theme::popup_hover())
                                .active(theme::popup_hover()),
                        )
                        .rounded(px(8.))
                        .with_size(px(COMPOSER_ICON_SIZE / BUTTON_ICON_SCALE))
                        .size(px(COMPOSER_BUTTON_SIZE))
                        .tooltip(tr("composer.emoji_gifs_stickers"))
                        .icon(symbol("mood", COMPOSER_ICON_SIZE, theme::text_muted())),
                )
                .open(self.fun_open.get())
                .on_open_change(move |open, window, cx| {
                    fun_open.set(*open);
                    if *open {
                        reset_picker.update(cx, |picker, cx| picker.reset(window, cx));
                    }
                })
                .content(move |_, window, cx| {
                    let popover = cx.entity().downgrade();
                    picker.update(cx, |picker, _| picker.set_popover(popover));
                    if gif_wanted.take() {
                        let picker = picker.clone();
                        window.defer(cx, move |window, cx| {
                            picker.update(cx, |picker, cx| picker.open_gifs(window, cx));
                        });
                    }
                    picker.clone()
                })
        });
        let attach = (can_attach && !self.files_refused(cx)).then(|| self.render_attach_button(cx));
        let markdown_mode = self.app.read(cx).markdown_mode;
        let post_layout = self.post_layout();
        let format_open = (self.format_bar_open() || post_layout) && !markdown_mode;
        let format_toggle = (!markdown_mode && !post_layout).then(|| {
            div()
                .id("composer-format")
                .button_named(format_toolbar::toggle_tooltip(format_open))
                .debug_selector(|| COMPOSER_FORMAT_TAG.into())
                .size(px(COMPOSER_BUTTON_SIZE))
                .flex_none()
                .flex()
                .items_center()
                .justify_center()
                .rounded(px(8.))
                .cursor_pointer()
                .when(format_open, |button| button.bg(theme::popup_hover()))
                .hover(|button| button.bg(theme::popup_hover()))
                .tooltip(move |window, cx| {
                    Tooltip::new(format_toolbar::toggle_tooltip(format_open)).build(window, cx)
                })
                .child(symbol(
                    format_toolbar::toggle_symbol(format_open),
                    COMPOSER_ICON_SIZE,
                    if format_open {
                        theme::accent_soft()
                    } else {
                        theme::text_muted()
                    },
                ))
                .on_mouse_down(MouseButton::Left, |_, window, cx| {
                    window.prevent_default();
                    cx.stop_propagation();
                })
                .on_click(cx.listener(|this, _, window, cx| this.toggle_format_bar(window, cx)))
        });
        let format_bar = format_open.then(|| self.render_format_bar(window, cx));
        let rewrite_row = self.render_rewrite_panel(cx);
        let rewriting = rewrite_row.is_some() && !post_layout;
        let table_remove = (!format_open && self.in_table(window, cx))
            .then(|| self.compact_table_remove_button(cx));
        let actions = h_flex()
            .debug_selector(|| COMPOSER_ACTIONS_TAG.into())
            .flex_none()
            .gap(px(COMPOSER_BUTTON_INSET))
            .children(format_toggle)
            .children(table_remove)
            .children(fun.map(|fun| {
                div()
                    .flex_none()
                    .debug_selector(|| "composer/fun".into())
                    .child(fun)
            }))
            .children(attach)
            .children(self.render_voice_button(cx))
            .children(self.render_rewrite_button(cx))
            .children(self.render_agent_actions_button(cx))
            .children(self.render_plus_button(cx));
        // Teams gives a code block the full width and keeps the actions right, beside Send.
        let below_code = self
            .draft
            .lines()
            .iter()
            .any(|kind| matches!(kind, LineKind::Code(_)));
        let narrow = self
            .composer_bounds
            .get()
            .is_some_and(|bounds| f32::from(bounds.size.width) < STACKED_ACTIONS_WIDTH);
        // Always decide against the inline width. A paragraph that fits only after the
        // buttons move must not put them back on the same row in the following frame.
        let multiline = self
            .input
            .read(cx)
            .fits_single_row_with_reserved_width(self.extra_input_width.get())
            == Some(false);
        let right_footer = below_code || (!narrow && multiline);
        let stacked = !post_layout && (right_footer || narrow);
        let extra_input_width = self.extra_input_width.clone();
        let mut send = Some(send);
        let (row_actions, stacked_actions, post_footer) = if rewriting {
            (None, None, None)
        } else if post_layout {
            (
                None,
                None,
                Some(self.render_post_footer(actions, can_send, cx)),
            )
        } else if stacked {
            (None, Some((actions, send.take())), None)
        } else {
            (Some(actions.ml(px(COMPOSER_BUTTON_INSET))), None, None)
        };
        if rewriting || !stacked || !right_footer {
            extra_input_width.set(px(0.));
        }
        let post_header = self.render_post_header(cx);
        let preview_switch = self.render_preview_switch(cx);
        let preview = self.render_preview(cx);
        let composer = cx.weak_entity();
        let tokens_composer = composer.clone();
        let menu_composer = composer.clone();
        let input = Textarea::new(&self.input)
            .line_box_height(px(COMPOSER_BUTTON_SIZE))
            .appearance(false)
            .bordered(false)
            .context_menu(move |menu, _, cx| match menu_composer.upgrade() {
                Some(composer) => composer.read(cx).spelling_menu(menu),
                None => menu,
            })
            .on_paste(move |item, window, cx| {
                composer
                    .update(cx, |this, cx| this.paste(item, window, cx))
                    .unwrap_or(false)
            })
            .token(move |context, _, cx| {
                if let Some(key) = custom_emoji::key(context.token())
                    && let Ok(image) = tokens_composer.read_with(cx, |this, cx| {
                        emoji_popup::custom_image(key, &this.app.read(cx).directory, 20.)
                    })
                {
                    return div()
                        .h(context.line_height())
                        .flex()
                        .items_center()
                        .when(context.is_selected(), |cell| cell.bg(theme::selection()))
                        .child(image)
                        .into_any_element();
                }
                let picture = tokens_composer.read_with(cx, |this, cx| {
                    emoji_pictures::render(context, &this.app.read(cx).directory)
                });
                if let Ok(Some(picture)) = picture {
                    return picture;
                }
                if context.is_block() && is_code_header_token(context.token()) {
                    let weak = tokens_composer.clone();
                    let (at, width) = (context.range().start, context.available_width());
                    if let Ok(header) = tokens_composer
                        .read_with(cx, |this, _| this.render_code_header(weak, at, width))
                    {
                        return header;
                    }
                }
                if context.is_block() && is_rule_token(context.token()) {
                    return render_rule_token(
                        context.available_width(),
                        context.line_height(),
                        context.is_selected(),
                    );
                }
                if context.is_block() && is_table_token(context.token()) {
                    let token_id = context.token().id().to_string();
                    let width = context.available_width();
                    let selected = context.is_selected();
                    if let Some(table) = tokens_composer
                        .read_with(cx, |this, _| {
                            this.render_table_token(
                                &token_id,
                                width,
                                selected,
                                tokens_composer.clone(),
                            )
                        })
                        .ok()
                        .flatten()
                    {
                        return table;
                    }
                }
                if let Some(id) = context
                    .is_block()
                    .then(|| super::image_id(context.token()))
                    .flatten()
                {
                    let preview = tokens_composer
                        .read_with(cx, |this, cx| this.picture(id, cx))
                        .ok()
                        .flatten();
                    let alt = matches!(preview, Some(PreviewImage::Inline { .. })).then(|| {
                        let composer = tokens_composer.clone();
                        let written = composer.read_with(cx, |this, _| this.tray.alt(id).is_some());
                        AltButton {
                            written: written.unwrap_or(false),
                            open: Rc::new(move |window, cx| {
                                alt_text::open_alt_text(&composer, id, window, cx)
                            }),
                        }
                    });
                    let remove_composer = tokens_composer.clone();
                    return inline_preview(
                        id,
                        preview,
                        context.available_width(),
                        context.is_selected(),
                        alt,
                        Rc::new(move |window, cx| {
                            remove_composer
                                .update(cx, |this, cx| this.remove_image_token(id, window, cx))
                                .ok();
                        }),
                    );
                }
                div()
                    .h(context.line_height())
                    .px(px(5.))
                    .rounded(px(5.))
                    .bg(if context.is_selected() {
                        theme::accent().opacity(0.4)
                    } else {
                        theme::mention_background(false)
                    })
                    .text_color(theme::mention_text())
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(context.token().label().clone())
                    .into_any_element()
            });
        let in_chat = self.destination(cx) == Destination::Chat;
        let choose_access: Option<AccessAction<Self>> = in_chat.then_some(Self::choose_file_access);
        let tray = can_attach
            .then(|| {
                render_tray(
                    &self.tray,
                    Self::remove_attachment,
                    Self::retry_attachment,
                    choose_access,
                    cx,
                )
            })
            .flatten();
        let notice = self.tray.notice().filter(|_| can_attach).map(|notice| {
            read_news("composer-notice", notice.to_owned())
                .w_full()
                .mb(px(6.))
                .text_size(theme::text_small())
                .text_color(theme::amber())
        });
        let composer_bounds = self.composer_bounds.clone();
        let bounds_composer = cx.weak_entity();
        let footer_composer = bounds_composer.clone();
        let single_line = {
            let state = self.input.read(cx);
            state
                .line_height()
                .is_none_or(|line_height| state.input_bounds().size.height < line_height * 2.)
        };
        let (inset, top, bottom) = if self.inline {
            (0., 0., 0.)
        } else {
            (20., 0., 16.)
        };
        let enter_hint = self.render_enter_hint(cx);
        // The hint takes the place of the space below the box.
        let bottom = if enter_hint.is_some() { 0. } else { bottom };
        v_flex()
            .w_full()
            .flex_none()
            .px(px(inset))
            .pt(px(top))
            .pb(px(bottom))
            .key_context(COMPOSER_KEY_CONTEXT)
            .on_action(cx.listener(|this, _: &ToggleBold, window, cx| {
                if this.link_editor.is_none() {
                    this.toggle_mark(MarkKind::Bold, window, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &ToggleItalic, window, cx| {
                if this.link_editor.is_none() {
                    this.toggle_mark(MarkKind::Italic, window, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &ToggleUnderline, window, cx| {
                if this.link_editor.is_none() {
                    this.toggle_mark(MarkKind::Underline, window, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &ToggleStrike, window, cx| {
                if this.link_editor.is_none() {
                    this.toggle_mark(MarkKind::Strike, window, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &ToggleSuperscript, window, cx| {
                if this.link_editor.is_none() {
                    this.toggle_mark(MarkKind::Superscript, window, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &ToggleSubscript, window, cx| {
                if this.link_editor.is_none() {
                    this.toggle_mark(MarkKind::Subscript, window, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &ToggleCode, window, cx| {
                if this.link_editor.is_none() {
                    this.toggle_mark(MarkKind::Code, window, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &EditLink, window, cx| {
                if !this.cell_has_focus(window, cx) {
                    this.edit_link(window, cx);
                }
            }))
            .on_action(
                cx.listener(|this, _: &PastePlainText, window, cx| this.paste_plain(window, cx)),
            )
            .on_action(
                cx.listener(|this, action: &spelling::ReplaceMisspelled, window, cx| {
                    this.replace_misspelled(action, window, cx)
                }),
            )
            .on_action(
                cx.listener(|this, action: &spelling::AddToDictionary, _, cx| {
                    this.add_to_dictionary(action, cx)
                }),
            )
            .on_action(|action: &toolbar::OpenDraftLink, _, cx| open_link(&action.url, cx))
            .on_action(cx.listener(|this, _: &toolbar::EditDraftLink, window, cx| {
                this.open_link_editor(window, cx)
            }))
            .on_action(
                cx.listener(|this, _: &toolbar::RemoveDraftLink, window, cx| {
                    this.remove_link(window, cx)
                }),
            )
            .on_action(cx.listener(|this, _: &InsertTableRowAbove, window, cx| {
                this.edit_table(TableEdit::InsertRowAbove, window, cx)
            }))
            .on_action(cx.listener(|this, _: &InsertTableRowBelow, window, cx| {
                this.edit_table(TableEdit::InsertRowBelow, window, cx)
            }))
            .on_action(cx.listener(|this, _: &InsertTableColumnLeft, window, cx| {
                this.edit_table(TableEdit::InsertColumnLeft, window, cx)
            }))
            .on_action(cx.listener(|this, _: &InsertTableColumnRight, window, cx| {
                this.edit_table(TableEdit::InsertColumnRight, window, cx)
            }))
            .on_action(cx.listener(|this, action: &SelectTableLine, window, cx| {
                this.select_table_line(action, window, cx)
            }))
            .on_action(cx.listener(|this, _: &DeleteTableRow, window, cx| {
                this.edit_table(TableEdit::DeleteRow, window, cx)
            }))
            .on_action(cx.listener(|this, _: &DeleteTableColumn, window, cx| {
                this.edit_table(TableEdit::DeleteColumn, window, cx)
            }))
            .on_action(cx.listener(|this, _: &DeleteTable, window, cx| {
                this.edit_table(TableEdit::DeleteTable, window, cx)
            }))
            .on_action(cx.listener(|this, _: &ScheduleSend, _, cx| this.open_schedule_picker(cx)))
            .on_action(cx.listener(|this, _: &ToggleFormatBar, window, cx| {
                this.toggle_format_bar(window, cx)
            }))
            .on_action(
                cx.listener(|_, _: &EditLastMessage, _, cx| cx.emit(ComposerEvent::EditLast)),
            )
            .on_action(cx.listener(|this, _: &InsertTableLine, window, cx| {
                this.open_table_menu(TableLineMenu::Insert, window, cx);
            }))
            .on_action(cx.listener(|this, _: &RemoveTableLine, window, cx| {
                this.open_table_menu(TableLineMenu::Remove, window, cx);
            }))
            .on_action(cx.listener(|this, _: &SetParagraph, window, cx| {
                this.set_paragraph_style(None, window, cx)
            }))
            .on_action(cx.listener(|this, _: &SetHeading1, window, cx| {
                this.set_paragraph_style(Some(1), window, cx)
            }))
            .on_action(cx.listener(|this, _: &SetHeading2, window, cx| {
                this.set_paragraph_style(Some(2), window, cx)
            }))
            .on_action(cx.listener(|this, _: &SetHeading3, window, cx| {
                this.set_paragraph_style(Some(3), window, cx)
            }))
            .on_action(cx.listener(|this, _: &ToggleCodeBlock, window, cx| {
                if this.input.focus_handle(cx).is_focused(window) {
                    this.toggle_code_block(window, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &ToggleQuote, window, cx| {
                if !this.cell_has_focus(window, cx) {
                    this.toggle_lines(LineKind::Quote, window, cx)
                }
            }))
            .on_action(cx.listener(|this, _: &ToggleNumberedList, window, cx| {
                if !this.cell_has_focus(window, cx) {
                    this.toggle_lines(LineKind::Numbered(0), window, cx)
                }
            }))
            .on_action(cx.listener(|this, _: &ToggleBulletedList, window, cx| {
                if !this.cell_has_focus(window, cx) {
                    this.toggle_lines(LineKind::Bullet(0), window, cx)
                }
            }))
            .on_action(cx.listener(|this, _: &ToggleImportant, window, cx| {
                this.toggle_important(window, cx)
            }))
            .on_action(cx.listener(|this, _: &AttachFile, window, cx| {
                if !this.files_refused(cx) {
                    this.open_picker(window, cx)
                }
            }))
            .capture_action(cx.listener(|this, _: &Undo, window, cx| {
                if this.side_input_focused(window, cx) {
                    return;
                }
                if this.link_editor.is_none() {
                    this.step_history(true, window, cx);
                    cx.stop_propagation();
                }
            }))
            .capture_action(cx.listener(|this, _: &Redo, window, cx| {
                if this.side_input_focused(window, cx) {
                    return;
                }
                if this.link_editor.is_none() {
                    this.step_history(false, window, cx);
                    cx.stop_propagation();
                }
            }))
            .capture_action(cx.listener(|this, _: &Copy, window, cx| {
                this.copy_or_cut(false, window, cx);
            }))
            .capture_action(cx.listener(|this, _: &Cut, window, cx| {
                this.copy_or_cut(true, window, cx);
            }))
            .capture_action(cx.listener(|this, _: &MoveUp, window, cx| {
                if this.side_input_focused(window, cx) {
                    return;
                }
                if this.step_in_menu(MenuKey::Up, window, cx) {
                    cx.stop_propagation();
                } else if this.cell_has_focus(window, cx) {
                    if this.table_key(TableKey::Up, window, cx) {
                        cx.stop_propagation();
                    }
                } else if this.link_editor.is_some() {
                } else if this.schedule.is_some() {
                    this.move_schedule_highlight(-1, cx);
                    cx.stop_propagation();
                } else if this.popup_takes_up(cx) {
                    this.move_highlight(-1, cx);
                    cx.stop_propagation();
                } else if this.editing.is_none()
                    && this.is_empty(cx)
                    && let Some(event) =
                        up_arrow_event(this.app.read(cx).account_chat_settings().up_arrow)
                {
                    cx.emit(event);
                    cx.stop_propagation();
                }
            }))
            .on_action(cx.listener(|this, _: &ScrollMessagesPageUp, window, cx| {
                this.paging_key(MovePageUp, window, cx)
            }))
            .on_action(cx.listener(|this, _: &ScrollMessagesPageDown, window, cx| {
                this.paging_key(MovePageDown, window, cx)
            }))
            .on_action(cx.listener(|this, _: &ScrollMessagesToTop, window, cx| {
                this.paging_key(MoveHome, window, cx)
            }))
            .on_action(cx.listener(|this, _: &ScrollMessagesToBottom, window, cx| {
                this.paging_key(MoveEnd, window, cx)
            }))
            .capture_action(cx.listener(|this, _: &MoveDown, window, cx| {
                if this.side_input_focused(window, cx) {
                    return;
                }
                if this.step_in_menu(MenuKey::Down, window, cx) {
                    cx.stop_propagation();
                } else if this.cell_has_focus(window, cx) {
                    if this.table_key(TableKey::Down, window, cx) {
                        cx.stop_propagation();
                    }
                } else if this.link_editor.is_some() {
                } else if this.schedule.is_some() {
                    this.move_schedule_highlight(1, cx);
                    cx.stop_propagation();
                } else if this.popup_is_open() {
                    this.move_highlight(1, cx);
                    cx.stop_propagation();
                } else if this.leave_quote(this.selection(cx).start, window, cx)
                    || this.leave_code_block(this.selection(cx).start, window, cx)
                {
                    cx.stop_propagation();
                }
            }))
            .capture_action(cx.listener(|this, _: &MoveRight, window, cx| {
                if !this.side_input_focused(window, cx)
                    && this.step_in_menu(MenuKey::Right, window, cx)
                {
                    cx.stop_propagation();
                    return;
                }
                this.step_out_of_quote(false, window, cx);
            }))
            .capture_action(cx.listener(|this, _: &MoveLeft, window, cx| {
                if !this.side_input_focused(window, cx)
                    && this.step_in_menu(MenuKey::Left, window, cx)
                {
                    cx.stop_propagation();
                    return;
                }
                this.step_out_of_quote(true, window, cx);
            }))
            .capture_action(cx.listener(|this, action: &Enter, window, cx| {
                if this.side_input_focused(window, cx) {
                    return;
                }
                if this.accept_menu(window, cx) {
                    cx.stop_propagation();
                } else if this.cell_has_focus(window, cx) {
                } else if this.link_editor.is_some() {
                    this.apply_link(window, cx);
                    cx.stop_propagation();
                } else if this.schedule.is_some() {
                    this.activate_schedule_row(window, cx);
                    cx.stop_propagation();
                } else if this.popup_row_is_highlighted() {
                    this.accept_popup(window, cx);
                    cx.stop_propagation();
                } else if !action.secondary && this.break_line(action.shift, window, cx) {
                    cx.stop_propagation();
                } else if enter_starts_line(
                    this.current_enter_behavior(cx),
                    action.shift,
                    action.secondary,
                ) {
                    cx.stop_propagation();
                    window.dispatch_action(
                        Box::new(Enter {
                            secondary: false,
                            shift: true,
                        }),
                        cx,
                    );
                } else if !action.shift && this.mention_is_pending() {
                    // It would send the half-typed mention as plain text.
                    cx.stop_propagation();
                }
            }))
            .capture_action(cx.listener(|this, _: &IndentInline, window, cx| {
                if this.side_input_focused(window, cx) {
                    return;
                }
                if this.table_key(TableKey::Next, window, cx) {
                    cx.stop_propagation();
                } else if this.link_editor.is_some() {
                    if this.step_link_field(false, window, cx) {
                        cx.stop_propagation();
                    }
                } else if this.popup_row_is_highlighted() {
                    this.accept_popup(window, cx);
                    cx.stop_propagation();
                } else if this.indent(false, window, cx) {
                    cx.stop_propagation();
                }
            }))
            .capture_action(cx.listener(|this, _: &OutdentInline, window, cx| {
                if this.side_input_focused(window, cx) {
                    return;
                }
                if this.table_key(TableKey::Previous, window, cx)
                    || this.step_link_field(true, window, cx)
                    || (this.link_editor.is_none() && this.indent(true, window, cx))
                {
                    cx.stop_propagation();
                }
            }))
            .capture_action(cx.listener(|this, _: &Backspace, window, cx| {
                if this.side_input_focused(window, cx) {
                    return;
                }
                if this.clear_table_line(window, cx) {
                    cx.stop_propagation();
                    return;
                }
                if this.link_editor.is_none()
                    && !this.cell_has_focus(window, cx)
                    && (this.undo_conversion(window, cx)
                        || this.backspace_at_start(window, cx)
                        || this.shorten_mention(true, window, cx)
                        || this.enter_table_beside(true, window, cx))
                {
                    cx.stop_propagation();
                }
            }))
            .capture_action(cx.listener(|this, _: &Delete, window, cx| {
                if this.side_input_focused(window, cx) {
                    return;
                }
                if this.clear_table_line(window, cx) {
                    cx.stop_propagation();
                    return;
                }
                if this.link_editor.is_none()
                    && !this.cell_has_focus(window, cx)
                    && (this.shorten_mention(false, window, cx)
                        || this.enter_table_beside(false, window, cx)
                        || this.delete_forward(window, cx))
                {
                    cx.stop_propagation();
                }
            }))
            .capture_action(
                cx.listener(|this, _: &DeleteToPreviousWordStart, window, cx| {
                    if !this.side_input_focused(window, cx)
                        && this.link_editor.is_none()
                        && !this.cell_has_focus(window, cx)
                        && this.shorten_mention(true, window, cx)
                    {
                        cx.stop_propagation();
                    }
                }),
            )
            .capture_action(cx.listener(|this, _: &DeleteToNextWordEnd, window, cx| {
                if !this.side_input_focused(window, cx)
                    && this.link_editor.is_none()
                    && !this.cell_has_focus(window, cx)
                    && this.shorten_mention(false, window, cx)
                {
                    cx.stop_propagation();
                }
            }))
            .capture_action(cx.listener(|this, _: &Escape, window, cx| {
                if this.fun_picker.read(cx).is_open(cx) {
                    let picker = this.fun_picker.clone();
                    if picker.update(cx, |picker, cx| picker.escape(window, cx)) {
                        this.focus(window, cx);
                        cx.stop_propagation();
                    }
                    return;
                }
                if this.table_picker.take().is_some()
                    || this.table_menu.take().is_some()
                    || this.close_format_menu(cx)
                    || this.code_language_menu.take().is_some()
                    || this.code_options_menu.take().is_some()
                    || this.table_selection.take().is_some()
                {
                    cx.notify();
                    cx.stop_propagation();
                    return;
                }
                if this.schedule.is_some() {
                    this.close_schedule(window, cx);
                    cx.stop_propagation();
                    return;
                }
                if this.link_editor.is_some() {
                    this.close_link_editor(window, cx);
                    cx.stop_propagation();
                    return;
                }
                if this.close_attach_menu(window, cx) || this.escape_app_picker(window, cx) {
                    cx.stop_propagation();
                    return;
                }
                if this.rewrite.open {
                    if !std::mem::take(&mut this.rewrite.adjust_menu) {
                        this.leave_rewrite(window, cx);
                    }
                    cx.notify();
                    cx.stop_propagation();
                    return;
                }
                if this.toolbar_requested(cx) && !this.format_bar_open() {
                    this.toolbar_dismissed = Some(this.selection(cx));
                    cx.notify();
                    cx.stop_propagation();
                    return;
                }
                if let Some(popup) = &this.emoji_popup {
                    this.emoji_dismissed_at = Some(popup.range.start);
                }
                if this.slash_popup.is_some() {
                    this.slash_dismissed = true;
                }
                if this.popup.is_some() || this.emoji_popup.is_some() || this.slash_popup.is_some()
                {
                    this.close_popup();
                    cx.notify();
                    cx.stop_propagation();
                } else if this.editing.is_some() {
                    this.cancel_edit(window, cx);
                    cx.stop_propagation();
                }
            }))
            .child(self.menu_press_probe(cx))
            .children(notice)
            .children(self.render_reply_strips(cx))
            .children(self.render_edit_strip(cx))
            .children(self.render_urgent_banner(cx))
            .children(self.render_audience_hint(cx))
            .children(self.render_meeting_chip())
            .children(self.render_link_preview(cx))
            .children(self.render_app_cards(cx))
            .children(self.render_link_access(cx))
            .children(self.render_send_suggestion(cx))
            .child(
                div()
                    .relative()
                    .w_full()
                    .children(self.render_popup(window, cx))
                    .children(self.render_slash_popup(cx))
                    .children(self.render_emoji_popup(window, cx))
                    .children(self.render_toolbar(focused, cx))
                    .children(self.render_code_language_menu(cx))
                    .children(self.render_code_options_menu(cx))
                    .children(self.render_menus(window, cx))
                    .children(self.cloud_picker.as_ref().map(|(picker, _)| picker.clone()))
                    .child(
                        v_flex()
                            .debug_selector(|| COMPOSER_BOX_TAG.into())
                            .relative()
                            .w_full()
                            .rounded(px(12.))
                            .bg(theme::surface_raised())
                            .border_1()
                            .border_color(if focused {
                                theme::accent()
                            } else if theme::shade() == theme::Shade::HighContrast {
                                theme::border_strong()
                            } else {
                                transparent_black()
                            })
                            .child(
                                canvas(
                                    move |bounds, window, cx| {
                                        let previous = composer_bounds.replace(Some(bounds));
                                        if previous.map(|previous| previous.size.width)
                                            != Some(bounds.size.width)
                                        {
                                            let composer = bounds_composer.clone();
                                            window.defer(cx, move |_, cx| {
                                                let _ = composer.update(cx, |_, cx| cx.notify());
                                            });
                                        }
                                    },
                                    |_, _, _, _| {},
                                )
                                .absolute()
                                .size_full(),
                            )
                            .children(post_header)
                            .children(self.render_cross_post_row(cx))
                            .children(format_bar)
                            .children(preview_switch)
                            .children(self.render_chat_subject(cx))
                            .children(self.render_importance_label(cx))
                            .children(tray)
                            .child(
                                h_flex()
                                    .w_full()
                                    .map(|row| {
                                        if single_line {
                                            row.items_center()
                                        } else {
                                            row.items_end()
                                        }
                                    })
                                    .py(px(COMPOSER_BUTTON_INSET))
                                    .px(px(COMPOSER_BUTTON_INSET))
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(|this, _, window, cx| {
                                            if window.default_prevented() || this.previewing {
                                                return;
                                            }
                                            window.prevent_default();
                                            if !this.has_focus(window, cx) {
                                                this.focus(window, cx);
                                            }
                                        }),
                                    )
                                    .child(
                                        div()
                                            .debug_selector(|| COMPOSER_INPUT_TAG.into())
                                            .flex_1()
                                            .min_w_0()
                                            .capture_any_mouse_down(cx.listener(
                                                |this, _: &MouseDownEvent, _, _| {
                                                    this.mouse_selecting = true;
                                                    this.toolbar_dismissed = None;
                                                    this.link_editor = None;
                                                },
                                            ))
                                            .capture_any_mouse_up(cx.listener(
                                                |this, _: &MouseUpEvent, _, cx| {
                                                    this.mouse_selecting = false;
                                                    cx.notify();
                                                },
                                            ))
                                            .on_mouse_up_out(
                                                MouseButton::Left,
                                                cx.listener(|this, _, _, cx| {
                                                    this.mouse_selecting = false;
                                                    cx.notify();
                                                }),
                                            )
                                            .map(|area| match preview {
                                                Some(preview) => area.child(preview),
                                                None => area.child(input),
                                            }),
                                    )
                                    .children(row_actions)
                                    .when_some(
                                        send.take_if(|_| !post_layout && !rewriting),
                                        |row, send| row.child(send_divider()).child(send),
                                    ),
                            )
                            .children(rewrite_row.map(|row| {
                                h_flex()
                                    .w_full()
                                    .items_end()
                                    .gap(px(COMPOSER_BUTTON_INSET))
                                    .px(px(COMPOSER_BUTTON_INSET))
                                    .pb(px(COMPOSER_BUTTON_INSET))
                                    .child(row)
                                    .children(send.filter(|_| !post_layout))
                            }))
                            .children(stacked_actions.map(|(actions, send)| {
                                h_flex()
                                    .debug_selector(|| COMPOSER_STACKED_ACTIONS_TAG.into())
                                    .w_full()
                                    .items_center()
                                    .px(px(COMPOSER_BUTTON_INSET))
                                    .pb(px(COMPOSER_BUTTON_INSET))
                                    .when(right_footer, |row| row.child(div().flex_1()))
                                    .child(actions)
                                    .when(!right_footer, |row| row.child(div().flex_1()))
                                    .when(right_footer && send.is_some(), |row| {
                                        row.child(send_divider())
                                    })
                                    .children(send)
                                    .when(right_footer, |row| {
                                        row.on_children_prepainted(move |children, window, cx| {
                                            if let [_, actions, .., send] = children.as_slice() {
                                                let reserved = send.union(actions).size.width
                                                    + px(COMPOSER_BUTTON_INSET);
                                                if extra_input_width.replace(reserved) != reserved {
                                                    let composer = footer_composer.clone();
                                                    window.defer(cx, move |_, cx| {
                                                        let _ = composer
                                                            .update(cx, |_, cx| cx.notify());
                                                    });
                                                }
                                            }
                                        })
                                    })
                            }))
                            .children(post_footer),
                    ),
            )
            .children(self.render_paste_hint())
            .children(enter_hint)
    }
}
