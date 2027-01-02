//! What Teams tells about a post that was sent to a channel by email.

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::stored::{AttachmentInfo, FileCard, FileKind};

pub const EMAIL_DETAILS_TYPE: &str = "application/vnd.rusty-teams.email-details";
/// Teams names no more, and counts the others.
const NAMED_RECIPIENTS: usize = 3;
const FILE_EXTENSION: &str = ".eml";

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct EmailDetails {
    pub recipients: Vec<String>,
    pub others: u64,
    /// The email as it arrived, a file in the channel's folder.
    pub original_url: Option<String>,
}

impl EmailDetails {
    pub fn of_native(native: &Value) -> Option<EmailDetails> {
        let found = &native["properties"]["emaildetails"];
        let found: Value = match found.as_str() {
            Some(text) => serde_json::from_str(text).ok()?,
            None => found.clone(),
        };
        let people = |list: &str| found[list].as_array().cloned().unwrap_or_default();
        let recipients: Vec<String> = (people("to").iter())
            .chain(&people("cc"))
            .filter_map(recipient)
            .collect();
        let original_url = (found["emailLink"].as_str())
            .filter(|url| url.starts_with("https://"))
            .map(str::to_owned);
        if recipients.is_empty() && original_url.is_none() {
            return None;
        }
        let all = (found["totalRecipients"].as_u64()).unwrap_or(recipients.len() as u64);
        let named: Vec<String> = recipients.into_iter().take(NAMED_RECIPIENTS).collect();
        Some(EmailDetails {
            others: all.saturating_sub(named.len() as u64),
            recipients: named,
            original_url,
        })
    }

    pub(crate) fn attachment(&self) -> Value {
        json!({
            "contentType": EMAIL_DETAILS_TYPE,
            "content": serde_json::to_string(self).unwrap_or_default(),
        })
    }

    pub fn from_attachments(attachments: &[AttachmentInfo]) -> Option<EmailDetails> {
        attachments
            .iter()
            .find(|attachment| attachment.content_type.as_deref() == Some(EMAIL_DETAILS_TYPE))
            .and_then(|attachment| serde_json::from_str(attachment.content.as_deref()?).ok())
    }

    /// The original as a file to download, named after the subject.
    pub fn original(&self, subject: Option<&str>) -> Option<FileCard> {
        let subject = subject.map(str::trim).filter(|subject| !subject.is_empty());
        Some(FileCard {
            name: format!("{}{FILE_EXTENSION}", subject.unwrap_or("email")),
            kind: FileKind::Other,
            content_type: None,
            size: None,
            open_url: self.original_url.clone()?,
        })
    }
}

fn recipient(person: &Value) -> Option<String> {
    ["name", "smtp"]
        .into_iter()
        .filter_map(|key| person[key].as_str())
        .map(str::trim)
        .find(|text| !text.is_empty())
        .map(str::to_owned)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::EmailDetails;

    #[test]
    fn three_recipients_are_named_and_the_others_counted() {
        let details = json!({
            "from": {"name": "Ada", "smtp": "ada@example.com"},
            "to": [{"name": "Incidents", "smtp": "incidents@example.com"}, {"name": "", "smtp": "bo@example.com"}],
            "cc": [{"name": "Cleo", "smtp": "cleo@example.com"}, {"name": "Dan", "smtp": "dan@example.com"}],
            "emailLink": "https://contoso.sharepoint.com/:u:/s/platform/abc",
        });
        let native = json!({"properties": {"emaildetails": details.to_string()}});
        let read = EmailDetails::of_native(&native).unwrap();
        assert_eq!(read.recipients, ["Incidents", "bo@example.com", "Cleo"]);
        assert_eq!(read.others, 1);
        let original = read.original(Some("Disk full")).unwrap();
        assert_eq!(original.name, "Disk full.eml");
        assert_eq!(read.original(Some(" ")).unwrap().name, "email.eml");

        let many = json!({"to": [{"name": "Incidents"}], "totalRecipients": 12});
        let many = json!({"properties": {"emaildetails": many}});
        let many = EmailDetails::of_native(&many).unwrap();
        assert_eq!((many.others, many.original(None)), (11, None));
    }

    #[test]
    fn other_messages_have_no_details() {
        for properties in [
            json!({}),
            json!({"emaildetails": ""}),
            json!({"emaildetails": "{}"}),
            json!({"emaildetails": {"emailLink": "file:///etc/passwd"}}),
        ] {
            let native = json!({"properties": properties});
            assert_eq!(EmailDetails::of_native(&native), None);
        }
    }
}
