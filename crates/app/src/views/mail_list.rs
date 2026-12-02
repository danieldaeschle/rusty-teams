//! Inbox list of the Mail tab (read and unread, newest first; unread rows marked with an accent
//! bar, a dot and bold text): native rows from Graph and a native preview of the clicked
//! message, no web view. "Open in Outlook" (preview or header) switches to full Outlook (on
//! Windows, in the app) or to the browser.

use chrono::Local;
use gpui_kit::assets::IconName;
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::{h_flex, tooltip::Tooltip, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::widgets::{icon, page_header};
use crate::app_state::AppState;
use crate::format;
use crate::i18n::tr;
use crate::mail_preview::MailPreview;
use crate::mail_unread::OUTLOOK_MAIL_URL;
use crate::theme;
use app_ui_kit::render::render_blocks;
use app_ui_kit::widgets::dot;

const HEADER_BUTTON_SIZE: f32 = 32.;

/// Embedded Outlook when the platform has it and the user wants it; the browser otherwise.
pub fn opens_in_app(state: &AppState) -> bool {
    crate::mail_embed::available() && state.mail_open_in_app
}

pub fn open_link(state: &Entity<AppState>, link: String, cx: &mut App) {
    if opens_in_app(state.read(cx)) {
        state.update(cx, |state, cx| state.open_outlook(Some(link), cx));
    } else {
        app_base::open_link::open_url(cx, &link);
    }
}

pub fn header(state: &Entity<AppState>) -> Div {
    let refresh = state.clone();
    let inbox = state.clone();
    page_header(&tr("rail.mail"))
        .child(header_button(
            "mail-refresh",
            IconName::RefreshCw,
            tr("mail.refresh"),
            move |cx| refresh.update(cx, |state, cx| state.refresh_mail_messages(cx)),
        ))
        .child(header_button(
            "mail-open-outlook",
            IconName::ExternalLink,
            tr("mail.open_outlook"),
            move |cx| open_link(&inbox, OUTLOOK_MAIL_URL.to_owned(), cx),
        ))
}

fn header_button(
    id: &'static str,
    glyph: IconName,
    tooltip: String,
    on_click: impl Fn(&mut App) + 'static,
) -> Stateful<Div> {
    div()
        .id(id)
        .size(px(HEADER_BUTTON_SIZE))
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(8.))
        .cursor_pointer()
        .hover(|button| button.bg(theme::popup_hover()))
        .tooltip(move |window, cx| Tooltip::new(tooltip.clone()).build(window, cx))
        .child(icon(glyph, 16., theme::text_soft()))
        .on_click(move |_, _, cx| on_click(cx))
}

pub fn body(state: &Entity<AppState>, cx: &App) -> AnyElement {
    let app = state.read(cx);
    if app.mail_messages.is_empty() {
        let text = if app.mail_messages_failed {
            tr("mail.list_failed")
        } else if app.mail_messages_loaded {
            tr("mail.no_mail")
        } else {
            tr("mail.loading")
        };
        return div()
            .px(px(16.))
            .py(px(12.))
            .text_size(px(13.))
            .text_color(theme::text_muted())
            .child(text)
            .into_any_element();
    }
    let today = Local::now().date_naive();
    let previewed = app
        .mail_preview
        .as_ref()
        .map(|preview| preview.id().to_owned());
    let rows = app.mail_messages.iter().enumerate().map(|(index, mail)| {
        let is_selected = previewed.as_deref() == Some(mail.id.as_str());
        let unread = !mail.is_read;
        let mail_for_click = mail.clone();
        let time = mail
            .received
            .map(|time| format::channel_time_label(time, today, app_base::format::Zone::Local))
            .unwrap_or_default();
        let subject = if mail.subject.is_empty() {
            tr("mail.no_subject")
        } else {
            mail.subject.clone()
        };
        let state = state.clone();
        v_flex()
            .id(("mail-row", index))
            .relative()
            .mx(px(8.))
            .px(px(10.))
            .py(px(8.))
            .when(is_selected, |row| row.bg(theme::surface_raised()))
            .gap(px(2.))
            .rounded(px(8.))
            .cursor_pointer()
            .hover(|row| row.bg(theme::popup_hover()))
            // Unread: accent bar on the left edge, dot, bold sender and subject, accent time.
            .when(unread, |row| {
                row.child(
                    div()
                        .absolute()
                        .left(px(0.))
                        .top(px(10.))
                        .bottom(px(10.))
                        .w(px(3.))
                        .rounded(px(2.))
                        .bg(theme::accent()),
                )
            })
            .when(!mail.from_address.is_empty(), |row| {
                let address = mail.from_address.clone();
                row.tooltip(move |window, cx| Tooltip::new(address.clone()).build(window, cx))
            })
            .child(
                h_flex()
                    .gap(px(8.))
                    .items_center()
                    .when(unread, |line| line.child(dot(8.)))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(px(14.))
                            .font_weight(if unread {
                                FontWeight::BOLD
                            } else {
                                FontWeight::NORMAL
                            })
                            .text_color(if unread {
                                theme::text()
                            } else {
                                theme::text_soft()
                            })
                            .child(mail.from_name.clone()),
                    )
                    .child(
                        div()
                            .flex_none()
                            .text_size(px(11.))
                            .text_color(if unread {
                                theme::accent_text()
                            } else {
                                theme::text_muted()
                            })
                            .child(time),
                    ),
            )
            .child(
                div()
                    .truncate()
                    .text_size(px(13.))
                    .when(unread, |line| line.font_weight(FontWeight::SEMIBOLD))
                    .text_color(if unread {
                        theme::text_strong()
                    } else {
                        theme::text_soft()
                    })
                    .child(subject),
            )
            .child(
                div()
                    .truncate()
                    .text_size(px(12.5))
                    .text_color(theme::text_muted())
                    .child(mail.preview.clone()),
            )
            .on_click(move |_, _, cx| {
                state.update(cx, |state, cx| state.preview_mail(&mail_for_click, cx))
            })
    });
    div()
        .id("mail-list")
        .flex_1()
        .min_h_0()
        .overflow_y_scrollbar()
        .child(v_flex().pb(px(8.)).children(rows))
        .into_any_element()
}

/// Main pane next to the list: the native preview, else a hint. Nothing of Outlook loads here.
pub fn pane(state: &Entity<AppState>, cx: &App) -> AnyElement {
    match state.read(cx).mail_preview.as_ref() {
        Some(preview) => preview_pane(state, preview, cx).into_any_element(),
        None => empty_pane(state).into_any_element(),
    }
}

fn preview_pane(state: &Entity<AppState>, preview: &MailPreview, cx: &App) -> Div {
    let app = state.read(cx);
    let fallback_link = app
        .mail_messages
        .iter()
        .find(|mail| mail.id == preview.id())
        .map(|mail| mail.web_link.clone());
    let (message, blocks, truncated) = match preview {
        MailPreview::Ready {
            message,
            blocks,
            truncated,
        } => (message, blocks, *truncated),
        MailPreview::Loading { .. } | MailPreview::Failed { .. } => {
            let failed = matches!(preview, MailPreview::Failed { .. });
            return v_flex()
                .size_full()
                .items_center()
                .justify_center()
                .gap(px(12.))
                .child(
                    div()
                        .text_size(px(14.))
                        .text_color(theme::text_muted())
                        .child(if failed {
                            tr("mail.preview_failed")
                        } else {
                            tr("mail.loading_message")
                        }),
                )
                .when_some(fallback_link.filter(|_| failed), |pane, link| {
                    pane.child(open_in_outlook_button(state, link))
                });
        }
    };
    let received = message
        .received
        .map(|time| {
            let local = time.with_timezone(&Local);
            format!(
                "{}, {}",
                app_base::format::long_date_label(local.date_naive()),
                local.format(app_base::format::clock_format())
            )
        })
        .unwrap_or_default();
    let sender = if message.from_address.is_empty() || message.from_address == message.from_name {
        message.from_name.clone()
    } else {
        format!("{} <{}>", message.from_name, message.from_address)
    };
    let subject = if message.subject.is_empty() {
        tr("mail.no_subject")
    } else {
        message.subject.clone()
    };
    let recipients_line = |label: String, names: &[String]| {
        (!names.is_empty()).then(|| {
            div()
                .truncate()
                .text_size(px(12.5))
                .text_color(theme::text_muted())
                .child(format!("{label} {}", names.join(", ")))
        })
    };
    let header = v_flex()
        .flex_none()
        .px(px(24.))
        .pt(px(20.))
        .pb(px(14.))
        .gap(px(6.))
        .border_b_1()
        .border_color(theme::border())
        .child(
            h_flex()
                .gap(px(12.))
                .items_start()
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_size(px(20.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme::text())
                        .child(subject),
                )
                .when(!message.web_link.is_empty(), |row| {
                    row.child(open_in_outlook_button(state, message.web_link.clone()))
                }),
        )
        .child(
            h_flex()
                .gap(px(12.))
                .items_baseline()
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_size(px(14.))
                        .font_weight(FontWeight::BOLD)
                        .text_color(theme::text())
                        .child(sender),
                )
                .child(
                    div()
                        .flex_none()
                        .text_size(px(12.))
                        .text_color(theme::text_muted())
                        .child(received),
                ),
        )
        .children(recipients_line(tr("mail.to"), &message.to))
        .children(recipients_line(tr("mail.cc"), &message.cc))
        .when(message.has_attachments, |header| {
            header.child(
                h_flex()
                    .gap(px(6.))
                    .items_center()
                    .text_size(px(12.5))
                    .text_color(theme::text_soft())
                    .child(icon(IconName::Paperclip, 14., theme::text_soft()))
                    .child(tr("mail.attachments_in_outlook")),
            )
        });
    let body = div()
        .id("mail-preview-body")
        .flex_1()
        .min_h_0()
        .overflow_y_scrollbar()
        .child(
            div()
                .px(px(24.))
                .py(px(16.))
                .w_full()
                .min_w(px(0.))
                .text_size(px(14.))
                .text_color(theme::text())
                .child(render_blocks(blocks, "mail-preview", false, cx))
                .when(truncated, |body| {
                    body.child(
                        div()
                            .pt(px(16.))
                            .text_size(px(12.5))
                            .text_color(theme::text_muted())
                            .child(tr("mail.preview_truncated")),
                    )
                }),
        );
    v_flex().size_full().child(header).child(body)
}

fn open_in_outlook_button(state: &Entity<AppState>, link: String) -> Stateful<Div> {
    let state = state.clone();
    div()
        .id("mail-preview-open-outlook")
        .flex_none()
        .px(px(12.))
        .py(px(5.))
        .rounded(px(8.))
        .bg(theme::surface_raised())
        .cursor_pointer()
        .hover(|button| button.bg(theme::popup_hover()))
        .text_size(px(13.))
        .child(tr("mail.open_in_outlook"))
        .on_click(move |_, _, cx| open_link(&state, link.clone(), cx))
}

/// Hint next to the list before a message is picked.
fn empty_pane(state: &Entity<AppState>) -> Div {
    let hint = tr("mail.pick_message");
    let inbox = state.clone();
    v_flex()
        .size_full()
        .items_center()
        .justify_center()
        .gap(px(12.))
        .child(icon(IconName::Mail, 40., theme::text_muted()))
        .child(
            div()
                .text_size(px(14.))
                .text_color(theme::text_muted())
                .child(hint),
        )
        .child(
            div()
                .id("mail-open-inbox")
                .px(px(14.))
                .py(px(6.))
                .rounded(px(8.))
                .bg(theme::surface_raised())
                .cursor_pointer()
                .hover(|button| button.bg(theme::popup_hover()))
                .text_size(px(13.))
                .child(tr("mail.open_outlook"))
                .on_click(move |_, _, cx| open_link(&inbox, OUTLOOK_MAIL_URL.to_owned(), cx)),
        )
}
