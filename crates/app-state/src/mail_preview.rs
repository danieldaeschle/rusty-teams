//! Native preview of a message from the unread list: the HTML body goes through the same
//! span parser and block layout as Teams messages, so no web view is needed to read it.
//! Remote images are not fetched (no tracking pixels); Outlook shows them.

use gpui_kit::Context;
use graph::{InboxMail, MailMessage};
use teams_core::{Span, html_to_spans};

use crate::app_state::AppState;
use crate::mail_unread::mail_changed;
use crate::render::{Block, layout_blocks, strip_image_placeholders};
use crate::runtime;

#[derive(Clone, Debug)]
pub enum MailPreview {
    Loading {
        id: String,
    },
    Ready {
        message: Box<MailMessage>,
        blocks: Vec<Block>,
    },
    Failed {
        id: String,
    },
}

impl MailPreview {
    pub fn id(&self) -> &str {
        match self {
            MailPreview::Loading { id } | MailPreview::Failed { id } => id,
            MailPreview::Ready { message, .. } => &message.id,
        }
    }
}

/// Keeps what is between `<body>` and `</body>`: a mail is a whole document, and the parser
/// would otherwise show the text of `<title>`.
pub fn mail_body_fragment(html: &str) -> &str {
    let lower = html.to_ascii_lowercase();
    let Some(open) = lower.find("<body") else {
        return html;
    };
    let Some(start) = lower[open..].find('>').map(|end| open + end + 1) else {
        return html;
    };
    let end = lower[start..]
        .rfind("</body")
        .map_or(html.len(), |end| start + end);
    &html[start..end]
}

/// Mail HTML lays out with one-column tables; shown as tables they become boxes in boxes.
fn unwrap_layout_tables(spans: Vec<Span>) -> Vec<Span> {
    let mut out = Vec::with_capacity(spans.len());
    for span in spans {
        match span {
            Span::Table { header, rows } => {
                let rows: Vec<Vec<Vec<Span>>> = rows
                    .into_iter()
                    .map(|row| row.into_iter().map(unwrap_layout_tables).collect())
                    .collect();
                let one_column = rows.iter().all(|row| row.len() <= 1);
                if one_column {
                    for cell in rows.into_iter().flatten() {
                        if cell.is_empty() {
                            continue;
                        }
                        if !out.is_empty() && !matches!(out.last(), Some(Span::LineBreak)) {
                            out.push(Span::LineBreak);
                        }
                        out.extend(cell);
                    }
                } else {
                    out.push(Span::Table { header, rows });
                }
            }
            Span::Bold(children) => out.push(Span::Bold(unwrap_layout_tables(children))),
            Span::Italic(children) => out.push(Span::Italic(unwrap_layout_tables(children))),
            Span::BlockQuote(children) => {
                out.push(Span::BlockQuote(unwrap_layout_tables(children)))
            }
            Span::Indent { level, children } => out.push(Span::Indent {
                level,
                children: unwrap_layout_tables(children),
            }),
            Span::Colored {
                color,
                background,
                children,
            } => out.push(Span::Colored {
                color,
                background,
                children: unwrap_layout_tables(children),
            }),
            Span::Sized(size, children) => {
                out.push(Span::Sized(size, unwrap_layout_tables(children)))
            }
            other => out.push(other),
        }
    }
    out
}

pub fn mail_blocks(html: &str) -> Vec<Block> {
    let spans = unwrap_layout_tables(html_to_spans(mail_body_fragment(html)));
    strip_image_placeholders(layout_blocks(&spans))
}

fn demo_message(mail: &InboxMail) -> MailMessage {
    MailMessage {
        id: mail.id.clone(),
        subject: mail.subject.clone(),
        from_name: mail.from_name.clone(),
        from_address: mail.from_address.clone(),
        to: vec!["Daniel Demo".to_owned()],
        cc: Vec::new(),
        received: mail.received,
        body_html: format!(
            "<p>Hi Daniel,</p><p>{}</p><ul><li>First point</li><li>Second point, see \
             <a href=\"https://contoso.example/notes\">the notes</a></li></ul>\
             <p>Thanks,<br><b>{}</b></p>",
            mail.preview, mail.from_name
        ),
        has_attachments: false,
        web_link: mail.web_link.clone(),
    }
}

impl AppState {
    /// Loads the message into the preview and marks it read, as Outlook does when it opens one.
    pub fn preview_mail(&mut self, mail: &InboxMail, cx: &mut Context<Self>) {
        if self.mail_preview.as_ref().is_some_and(|preview| {
            preview.id() == mail.id && !matches!(preview, MailPreview::Failed { .. })
        }) {
            return;
        }
        if self.mode.demo {
            let message = demo_message(mail);
            let blocks = mail_blocks(&message.body_html);
            self.mail_preview = Some(MailPreview::Ready {
                message: Box::new(message),
                blocks,
            });
            self.mark_mail_read_locally(&mail.id);
            mail_changed(cx);
            return;
        }
        let Some(engine) = self.engine.clone() else {
            return;
        };
        let id = mail.id.clone();
        self.mail_preview = Some(MailPreview::Loading { id: id.clone() });
        mail_changed(cx);
        let receiver = runtime::spawn(async move {
            let message = engine.remote().mail_message(&id).await;
            if message.is_ok() {
                let _ = engine.remote().mark_mail_read(&id).await;
            }
            message
        });
        let id = mail.id.clone();
        cx.spawn(async move |this, cx| {
            let Ok(result) = receiver.await else {
                return;
            };
            this.update(cx, |state, cx| {
                if state.mail_preview.as_ref().map(MailPreview::id) != Some(id.as_str()) {
                    return;
                }
                state.mail_preview = Some(match result {
                    Ok(message) => {
                        state.mark_mail_read_locally(&message.id);
                        let blocks = mail_blocks(&message.body_html);
                        MailPreview::Ready {
                            message: Box::new(message),
                            blocks,
                        }
                    }
                    Err(error) => {
                        crate::diagnostics::record(format!("mail: message not read: {error}"));
                        MailPreview::Failed { id }
                    }
                });
                state.refresh_mail_unread(cx);
                mail_changed(cx);
            })
            .ok();
        })
        .detach();
    }

    /// The row turns read at once instead of on the next poll, and the badge follows.
    pub(crate) fn mark_mail_read_locally(&mut self, id: &str) {
        let Some(mail) = self
            .mail_messages
            .iter_mut()
            .find(|mail| mail.id == id && !mail.is_read)
        else {
            return;
        };
        mail.is_read = true;
        if let Some(unread) = self.mail_unread.as_mut() {
            *unread = unread.saturating_sub(1);
        }
    }

    pub fn close_mail_preview(&mut self, cx: &mut Context<Self>) {
        if self.mail_preview.take().is_some() {
            mail_changed(cx);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_only_the_body_of_a_whole_document() {
        let html = "<html><head><title>Ignored</title><style>p{}</style></head>\
                    <BODY class=\"x\"><p>Hello</p></BODY></html>";
        assert_eq!(mail_body_fragment(html), "<p>Hello</p>");
        assert_eq!(mail_body_fragment("<p>fragment</p>"), "<p>fragment</p>");
    }

    #[test]
    fn one_column_layout_tables_become_paragraphs() {
        let html = "<body><table><tr><td><p>Header</p></td></tr>\
                    <tr><td><table><tr><td>Inner</td></tr></table></td></tr></table></body>";
        let spans = unwrap_layout_tables(html_to_spans(mail_body_fragment(html)));
        assert!(!spans.iter().any(|span| matches!(span, Span::Table { .. })));
        let text = format!("{spans:?}");
        assert!(text.contains("Header") && text.contains("Inner"));
    }

    #[test]
    fn real_tables_stay_tables() {
        let html = "<table><tr><th>A</th><th>B</th></tr><tr><td>1</td><td>2</td></tr></table>";
        let spans = unwrap_layout_tables(html_to_spans(html));
        assert!(matches!(spans.first(), Some(Span::Table { .. })));
    }

    #[test]
    fn the_title_of_a_document_is_not_shown() {
        let blocks =
            mail_blocks("<html><head><title>Secret title</title></head><body>Hi</body></html>");
        assert!(!format!("{blocks:?}").contains("Secret title"));
        assert!(format!("{blocks:?}").contains("Hi"));
    }
}
