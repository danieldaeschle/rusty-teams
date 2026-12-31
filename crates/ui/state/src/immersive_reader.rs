//! Immersive Reader: a message in Microsoft's reader page, in place of the chat list and the
//! conversation. The page needs a web view, so there is none where the app has no web view.

use std::sync::Arc;

use app_base::ui_locale::tr;
use chatsvc::immersive_reader::{Reading, reader_config};
use gpui_kit::Context;
use serde_json::{Value, json};
use teams_core::{ForwardHeader, message_html};

use crate::app_state::AppState;
use crate::documents::OpenPage;
use crate::rows::MessageRow;

const TEMPLATE: &str = include_str!("immersive_reader.html");
/// As long as Teams waits for the page.
const TIMEOUT_MS: u64 = 15_000;
const TOKEN_MARGIN_MS: u64 = 60_000;

/// What the page around the reader reports.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReaderEvent {
    Exit,
    Failed,
    /// A link that wants a window of its own.
    Link(String),
}

impl ReaderEvent {
    pub fn parse(raw: &str) -> Option<ReaderEvent> {
        let message: Value = serde_json::from_str(raw).ok()?;
        if message["kind"] == "newWindow" {
            return message["url"]
                .as_str()
                .map(|url| ReaderEvent::Link(url.to_owned()));
        }
        if message["kind"] != "reader" {
            return None;
        }
        match message["event"].as_str()? {
            "exit" => Some(ReaderEvent::Exit),
            "failed" => Some(ReaderEvent::Failed),
            _ => None,
        }
    }
}

fn page_html(reading: &Reading, background: u32) -> String {
    let mut config = reader_config(reading);
    config["timeoutMs"] = json!(TIMEOUT_MS);
    config["marginMs"] = json!(TOKEN_MARGIN_MS);
    // The text of the message goes in last: nothing in it may be taken for a placeholder.
    TEMPLATE
        .replace("__BACKGROUND__", &format!("#{background:06x}"))
        .replace("__ACQUIRE__", &session::token_acquirer_script())
        .replace("__CONFIG__", &config.to_string().replace('<', "\\u003c"))
}

impl AppState {
    pub fn reads_immersively(&self, message: &MessageRow) -> bool {
        self.web_pages.is_some()
            && self.engine.is_some()
            && self.allow_immersive_reader
            && !message.deleted
            // A message still sending is not stored under an id yet.
            && message.key.parse::<u64>().is_ok()
            && !message.blocks.is_empty()
            && message.voice_notes.is_empty()
            && message.policy_mark.is_none()
    }

    pub fn open_immersive_reader(
        &mut self,
        conversation_id: &str,
        message_id: &str,
        cx: &mut Context<Self>,
    ) {
        let Some(record) = self.message_record(conversation_id, message_id) else {
            return;
        };
        let body_html = message_html(&record, &|_| None, &|forward| ForwardHeader {
            sender: forward
                .sender_id
                .as_deref()
                .and_then(|sender| self.profiles.get(sender))
                .and_then(|entry| entry.profile.as_deref()?.display_name.clone()),
            time: forward.sent_at.map(app_base::format::quote_time_label),
            loading: Some(tr("state.forward.loading")),
            unavailable: Some(tr("state.forward.unavailable")),
        });
        let html = page_html(
            &Reading {
                sender: record.sender_name.as_deref().unwrap_or_default(),
                sent_at: &app_base::format::quote_time_label(record.created_at),
                subject: record.subject.as_deref(),
                body_html: &body_html,
            },
            crate::theme::background_hex(),
        );
        self.open_page(OpenPage::Reader(Arc::from(html)), cx);
    }

    /// The reader did not come up. Teams takes it away as well.
    pub fn immersive_reader_failed(&mut self, cx: &mut Context<Self>) {
        self.close_document(cx);
        self.raise_notice(tr("contacts.load_failed"), None, cx);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_message_cannot_leave_its_place_in_the_page() {
        let reading = Reading {
            sender: "Ada",
            sent_at: "12:30",
            subject: None,
            body_html: "</script><b>__ACQUIRE__ __BACKGROUND__</b>",
        };
        let html = page_html(&reading, 0x101010);
        assert_eq!(html.matches("</script>").count(), 1);
        assert!(html.contains("background: #101010"));
        assert!(html.contains("__ACQUIRE__ __BACKGROUND__"));
        assert!(!html.contains("__CONFIG__"));
    }

    #[test]
    fn only_the_reader_page_reports_that_it_ended() {
        let event = |raw: &str| ReaderEvent::parse(raw);
        assert_eq!(
            event(r#"{"kind":"reader","event":"exit"}"#),
            Some(ReaderEvent::Exit)
        );
        assert_eq!(
            event(r#"{"kind":"reader","event":"failed"}"#),
            Some(ReaderEvent::Failed)
        );
        assert_eq!(event(r#"{"kind":"sdk","event":"exit"}"#), None);
        assert_eq!(event("exit"), None);
        assert_eq!(
            event(r#"{"kind":"newWindow","url":"https://example.com/"}"#),
            Some(ReaderEvent::Link("https://example.com/".into()))
        );
    }
}
