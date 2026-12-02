//! Outlook inbox through Graph for the Mail tab: the unread count (badge of the Mail button),
//! the inbox list, one message for the native preview, and marking it read.

use chrono::{DateTime, Utc};
use serde_json::{Value, json};
use session::{Method, Scope};

use crate::client::Graph;
use crate::error::{Error, Result};
use crate::urls;

/// The Teams client holds `Mail.ReadWrite` on Graph; a narrower `Mail.Read` is not granted to it.
const MAIL_SCOPE: &str = "Mail.ReadWrite";

/// A 200 answer that does not parse. The body is left out: it can hold a subject, a sender or
/// the text of a mail, and errors end up in the diagnostics log.
fn unexpected_shape(url: &str) -> Error {
    Error::from(session::Error::Api {
        status: 200,
        url: url.to_owned(),
        message: "unexpected response shape".to_owned(),
        body: Box::new(Value::Null),
    })
}

impl Graph {
    pub async fn inbox_unread_count(&self) -> Result<u32> {
        let url = urls::inbox_unread();
        let body = self.get(&url, &Scope::graph(MAIL_SCOPE)).await?;
        parse_unread_count(&body).ok_or_else(|| unexpected_shape(&url))
    }
}

/// Enough of an inbox message for one row of the list; `web_link` opens it in Outlook on the web.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InboxMail {
    pub id: String,
    pub subject: String,
    pub from_name: String,
    pub from_address: String,
    pub received: Option<DateTime<Utc>>,
    pub preview: String,
    pub is_read: bool,
    pub web_link: String,
}

const INBOX_LIST_SIZE: usize = 50;

impl Graph {
    pub async fn inbox_messages(&self) -> Result<Vec<InboxMail>> {
        let url = urls::inbox_messages(INBOX_LIST_SIZE);
        let body = self.get(&url, &Scope::graph(MAIL_SCOPE)).await?;
        if body.get("value").and_then(Value::as_array).is_none() {
            return Err(unexpected_shape(&url));
        }
        Ok(parse_inbox_messages(&body))
    }
}

/// One message opened from the list, for the native preview.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MailMessage {
    pub id: String,
    pub subject: String,
    pub from_name: String,
    pub from_address: String,
    pub to: Vec<String>,
    pub cc: Vec<String>,
    pub received: Option<DateTime<Utc>>,
    /// Always HTML: a plain-text body is escaped and its line breaks kept.
    pub body_html: String,
    pub has_attachments: bool,
    pub web_link: String,
}

impl Graph {
    pub async fn mail_message(&self, id: &str) -> Result<MailMessage> {
        let url = urls::mail_message_body(id);
        let body = self.get(&url, &Scope::graph(MAIL_SCOPE)).await?;
        parse_mail_message(&body).ok_or_else(|| unexpected_shape(&url))
    }

    /// Reading the body through Graph does not mark it read, unlike opening it in Outlook.
    pub async fn mark_mail_read(&self, id: &str) -> Result<()> {
        let url = urls::mail_message(id);
        let answer = self
            .session()
            .request(
                Method::Patch,
                &url,
                &Scope::graph(MAIL_SCOPE),
                Some(json!({"isRead": true})),
            )
            .await?;
        if !answer.is_success() {
            return Err(session::Error::api(answer.status, &url, answer.body).into());
        }
        Ok(())
    }
}

fn text(value: Option<&Value>) -> String {
    value
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim()
        .to_owned()
}

fn sender(message: &Value) -> (String, String) {
    let sender = message.pointer("/from/emailAddress");
    let address = text(sender.and_then(|sender| sender.get("address")));
    let name = Some(text(sender.and_then(|sender| sender.get("name"))))
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| address.clone());
    (name, address)
}

fn received(message: &Value) -> Option<DateTime<Utc>> {
    message
        .get("receivedDateTime")
        .and_then(Value::as_str)
        .and_then(|time| DateTime::parse_from_rfc3339(time).ok())
        .map(|time| time.with_timezone(&Utc))
}

fn recipients(message: &Value, field: &str) -> Vec<String> {
    message
        .get(field)
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|recipient| {
            let address = recipient.get("emailAddress")?;
            let name = text(address.get("name"));
            let name = if name.is_empty() {
                text(address.get("address"))
            } else {
                name
            };
            (!name.is_empty()).then_some(name)
        })
        .collect()
}

pub(crate) fn text_to_html(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace("\r\n", "\n")
        .split('\n')
        .collect::<Vec<_>>()
        .join("<br>")
}

pub(crate) fn parse_mail_message(message: &Value) -> Option<MailMessage> {
    let id = text(message.get("id"));
    if id.is_empty() {
        return None;
    }
    let (from_name, from_address) = sender(message);
    let content = message
        .pointer("/body/content")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let is_html = message
        .pointer("/body/contentType")
        .and_then(Value::as_str)
        .is_some_and(|kind| kind.eq_ignore_ascii_case("html"));
    Some(MailMessage {
        id,
        subject: text(message.get("subject")),
        from_name,
        from_address,
        to: recipients(message, "toRecipients"),
        cc: recipients(message, "ccRecipients"),
        received: received(message),
        body_html: if is_html {
            content.to_owned()
        } else {
            text_to_html(content)
        },
        has_attachments: message
            .get("hasAttachments")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        web_link: text(message.get("webLink")),
    })
}

pub(crate) fn parse_inbox_messages(body: &Value) -> Vec<InboxMail> {
    body.get("value")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|message| {
            let id = text(message.get("id"));
            let web_link = text(message.get("webLink"));
            if id.is_empty() || web_link.is_empty() {
                return None;
            }
            let (from_name, from_address) = sender(message);
            Some(InboxMail {
                id,
                subject: text(message.get("subject")),
                from_name,
                from_address,
                received: received(message),
                preview: text(message.get("bodyPreview"))
                    .split_whitespace()
                    .collect::<Vec<_>>()
                    .join(" "),
                is_read: message
                    .get("isRead")
                    .and_then(Value::as_bool)
                    .unwrap_or(false),
                web_link,
            })
        })
        .collect()
}

pub(crate) fn parse_unread_count(body: &Value) -> Option<u32> {
    let count = body.get("unreadItemCount")?.as_u64()?;
    Some(u32::try_from(count).unwrap_or(u32::MAX))
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn reads_the_unread_count_of_the_inbox() {
        let body = json!({
            "@odata.context": "https://graph.microsoft.com/v1.0/$metadata#users('id')/mailFolders(unreadItemCount)/$entity",
            "id": "AAMkAD",
            "unreadItemCount": 7
        });
        assert_eq!(parse_unread_count(&body), Some(7));
        assert_eq!(parse_unread_count(&json!({"unreadItemCount": 0})), Some(0));
    }

    #[test]
    fn a_body_without_a_count_is_not_a_count() {
        assert_eq!(parse_unread_count(&json!({})), None);
        assert_eq!(parse_unread_count(&json!({"unreadItemCount": "7"})), None);
        assert_eq!(parse_unread_count(&json!({"unreadItemCount": -1})), None);
    }

    #[test]
    fn reads_the_rows_of_the_inbox_list() {
        let body = json!({"value": [
            {
                "id": "AAMk1",
                "subject": " Release notes ",
                "from": {"emailAddress": {"name": "Mara Lindqvist", "address": "mara@contoso.com"}},
                "receivedDateTime": "2026-11-22T09:30:00Z",
                "bodyPreview": "Hi all,\r\n\r\nthe notes   are ready",
                "webLink": "https://outlook.office365.com/owa/?ItemID=AAMk1&exvsurl=1&viewmodel=ReadMessageItem"
            },
            {
                "id": "AAMk2",
                "subject": "",
                "isRead": true,
                "from": {"emailAddress": {"name": "", "address": "noreply@contoso.com"}},
                "receivedDateTime": "not a date",
                "webLink": "https://outlook.office365.com/owa/?ItemID=AAMk2"
            },
            {"id": "AAMk3", "subject": "no link"}
        ]});
        let mails = parse_inbox_messages(&body);
        assert_eq!(mails.len(), 2);
        assert_eq!(mails[0].subject, "Release notes");
        assert_eq!(mails[0].from_name, "Mara Lindqvist");
        assert_eq!(mails[0].preview, "Hi all, the notes are ready");
        assert_eq!(
            mails[0].received,
            Some(
                DateTime::parse_from_rfc3339("2026-11-22T09:30:00Z")
                    .unwrap()
                    .with_timezone(&Utc)
            )
        );
        assert!(!mails[0].is_read);
        assert!(mails[1].is_read);
        assert_eq!(mails[1].from_name, "noreply@contoso.com");
        assert_eq!(mails[1].received, None);
        assert_eq!(parse_inbox_messages(&json!({})), Vec::new());
    }

    #[test]
    fn the_list_url_takes_read_and_unread_newest_first() {
        let url = urls::inbox_messages(50);
        assert!(url.contains(
            "/v1.0/me/mailFolders/inbox/messages?$orderby=receivedDateTime%20desc&$top=50&$select="
        ));
        assert!(url.contains(",isRead,"));
        assert!(!url.contains("$filter"));
        assert!(!url.contains(' '));
    }

    #[test]
    fn reads_an_opened_message_with_its_recipients_and_html_body() {
        let body = json!({
            "id": "AAMk1",
            "subject": "Release notes",
            "from": {"emailAddress": {"name": "Mara Lindqvist", "address": "mara@contoso.com"}},
            "toRecipients": [
                {"emailAddress": {"name": "Lea Schneider", "address": "lea@contoso.com"}},
                {"emailAddress": {"name": "", "address": "team@contoso.com"}}
            ],
            "ccRecipients": [],
            "receivedDateTime": "2026-11-22T09:30:00Z",
            "body": {"contentType": "html", "content": "<html><body><p>Hi <b>all</b></p></body></html>"},
            "hasAttachments": true,
            "webLink": "https://outlook.office365.com/owa/?ItemID=AAMk1"
        });
        let message = parse_mail_message(&body).unwrap();
        assert_eq!(message.to, ["Lea Schneider", "team@contoso.com"]);
        assert!(message.cc.is_empty());
        assert_eq!(
            message.body_html,
            "<html><body><p>Hi <b>all</b></p></body></html>"
        );
        assert!(message.has_attachments);
        assert_eq!(parse_mail_message(&json!({"subject": "no id"})), None);
    }

    #[test]
    fn a_plain_text_body_becomes_escaped_html() {
        let body = json!({
            "id": "AAMk2",
            "body": {"contentType": "text", "content": "a < b & c\r\nnext line"}
        });
        assert_eq!(
            parse_mail_message(&body).unwrap().body_html,
            "a &lt; b &amp; c<br>next line"
        );
    }

    #[test]
    fn message_ids_are_path_encoded() {
        assert!(urls::mail_message("AAMk+a/b=").ends_with("/v1.0/me/messages/AAMk%2Ba%2Fb%3D"));
        assert!(urls::mail_message_body("x").contains("/messages/x?$select=id,subject,from,"));
    }

    #[test]
    fn the_url_asks_only_for_the_count() {
        assert!(
            urls::inbox_unread().ends_with("/v1.0/me/mailFolders/inbox?$select=unreadItemCount")
        );
    }
}
