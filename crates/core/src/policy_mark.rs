//! The mark that Teams puts on a message a rule of the organization stopped or warns about.
use std::borrow::Cow;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use store::MessageRecord;

use crate::stored::{AttachmentInfo, attachments};

pub const POLICY_MARK_TYPE: &str = "application/vnd.rusty-teams.policy-mark";
const BLOCKED: u64 = 1;
const WARNING: u64 = 2;
/// Bit of `userAction`: the sender told the admin that the rule is wrong here.
const REPORTED: u64 = 2;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum PolicyRule {
    /// Data loss prevention, and communication compliance.
    Organization,
    HarmfulContent,
    FileType,
    HarmfulLink,
    Phishing,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct PolicyMark {
    pub rule: PolicyRule,
    pub blocked: bool,
    #[serde(default)]
    pub reported: bool,
    /// The sender can look up what to do about it.
    #[serde(default)]
    pub has_case: bool,
}

impl PolicyMark {
    pub fn of_native(native: &Value) -> Option<PolicyMark> {
        let found = &native["properties"]["policyViolation"];
        let found = match found.as_str() {
            Some(text) => serde_json::from_str(text).ok()?,
            None => found.clone(),
        };
        let blocked = match found["state"].as_u64()? {
            BLOCKED => true,
            WARNING => false,
            _ => return None,
        };
        let kind = found["violationType"].as_str().map(str::to_lowercase);
        let rule = match (kind.as_deref(), blocked) {
            (Some("zap"), true) => PolicyRule::HarmfulContent,
            (Some("wft"), true) => PolicyRule::FileType,
            (Some("mu"), false) => PolicyRule::HarmfulLink,
            (Some("pd"), false) => PolicyRule::Phishing,
            (None | Some("zap" | "dlp" | "cc" | "wft" | "mu" | "pd"), _) => {
                PolicyRule::Organization
            }
            _ => return None,
        };
        Some(PolicyMark {
            rule,
            blocked,
            reported: found["userAction"].as_u64() == Some(REPORTED),
            has_case: chatsvc::policy_case::sender_copy_id(&found).is_some(),
        })
    }

    /// A message that is only flagged shows its mark to the sender alone.
    pub fn is_shown(&self, own: bool) -> bool {
        own || self.blocked || self.rule != PolicyRule::Organization
    }

    pub(crate) fn attachment(&self) -> Value {
        json!({
            "contentType": POLICY_MARK_TYPE,
            "content": serde_json::to_string(self).unwrap_or_default(),
        })
    }

    pub fn from_attachments(attachments: &[AttachmentInfo]) -> Option<PolicyMark> {
        attachments
            .iter()
            .find(|attachment| attachment.content_type.as_deref() == Some(POLICY_MARK_TYPE))
            .and_then(|attachment| serde_json::from_str(attachment.content.as_deref()?).ok())
    }
}

/// The chat list knows no reader, so a blocked message has no line there.
pub(crate) fn is_blocked(attachments: &[AttachmentInfo]) -> bool {
    PolicyMark::from_attachments(attachments).is_some_and(|mark| mark.blocked)
}

/// Whether the content of a message must stay away from its reader. Its sender still sees it.
pub fn hides_content(record: &MessageRecord, my_user_id: Option<&str>) -> bool {
    let own = my_user_id.is_some() && record.sender_id.as_deref() == my_user_id;
    !own && record.attachments_json.contains(POLICY_MARK_TYPE) && is_blocked(&attachments(record))
}

/// The message as its reader may see it: of a blocked message from somebody else only the mark.
pub fn without_blocked_content<'a>(
    record: &'a MessageRecord,
    my_user_id: Option<&str>,
) -> Cow<'a, MessageRecord> {
    if !hides_content(record, my_user_id) {
        return Cow::Borrowed(record);
    }
    let marks: Vec<AttachmentInfo> = attachments(record)
        .into_iter()
        .filter(|attachment| attachment.content_type.as_deref() == Some(POLICY_MARK_TYPE))
        .collect();
    Cow::Owned(MessageRecord {
        body_html: String::new(),
        subject: None,
        attachments_json: serde_json::to_string(&marks).unwrap_or_default(),
        ..record.clone()
    })
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use store::MessageRecord;

    use super::{PolicyMark, PolicyRule, without_blocked_content};
    use crate::preview::OwnedPreview;

    #[test]
    fn only_the_sender_reads_a_blocked_message() {
        let blocked = PolicyMark {
            rule: PolicyRule::Organization,
            blocked: true,
            reported: false,
            has_case: false,
        };
        let record = MessageRecord {
            sender_id: Some("ada".into()),
            body_html: "<p>secret</p>".into(),
            attachments_json: json!([{
                "content_type": super::POLICY_MARK_TYPE,
                "content": serde_json::to_string(&blocked).unwrap(),
            }])
            .to_string(),
            ..Default::default()
        };
        let text = |reader| without_blocked_content(&record, reader).body_html.clone();
        assert_eq!(text(Some("ada")), "<p>secret</p>");
        assert_eq!(text(Some("bob")), "");
        assert_eq!(text(None), "");
        assert_eq!(OwnedPreview::from_record(&record).text, None);
    }

    fn mark(violation: Value) -> Option<PolicyMark> {
        PolicyMark::of_native(&json!({"properties": {"policyViolation": violation}}))
    }

    #[test]
    fn a_mark_is_read_as_an_object_and_as_text() {
        let blocked = PolicyMark {
            rule: PolicyRule::Organization,
            blocked: true,
            reported: false,
            has_case: false,
        };
        let violation = json!({"state": 1, "violationType": "dlp", "userAction": 0});
        assert_eq!(mark(json!(violation.to_string())), Some(blocked));
        assert_eq!(mark(violation.clone()), Some(blocked));
        let mut with_case = violation;
        with_case["genericStreamItemId"] = json!("7");
        assert!(mark(with_case).unwrap().has_case);
        assert_eq!(mark(json!({"state": 1})), Some(blocked));
        assert_eq!(mark(json!({"state": 0, "violationType": "dlp"})), None);
        assert_eq!(mark(json!({"state": 1, "violationType": "new"})), None);
        assert_eq!(mark(Value::Null), None);
    }

    #[test]
    fn each_rule_has_its_state() {
        for (kind, state, rule) in [
            ("ZAP", 1, PolicyRule::HarmfulContent),
            ("wft", 1, PolicyRule::FileType),
            ("mu", 2, PolicyRule::HarmfulLink),
            ("pd", 2, PolicyRule::Phishing),
            ("cc", 1, PolicyRule::Organization),
        ] {
            let found = mark(json!({"state": state, "violationType": kind})).unwrap();
            assert_eq!((found.rule, found.blocked), (rule, state == 1), "{kind}");
            assert!(found.is_shown(false), "{kind}");
        }
        let flagged = mark(json!({"state": 2, "violationType": "dlp", "userAction": 2})).unwrap();
        assert!(flagged.reported && flagged.is_shown(true) && !flagged.is_shown(false));
    }
}
