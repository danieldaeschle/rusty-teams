//! A message that a rule of the organization stopped or flagged, and what its sender may do.
use serde_json::{Value, json};

use crate::error::Result;
use crate::messages::{ConversationRef, MessageTransport, Messages, edit_body, kept_properties};

/// Where Teams keeps the text of the message and the words of the rule, for the sender alone.
const SENDER_COPIES: &str = "48:generic";
const FLAGGED: u64 = 2;
const RELEASED: u64 = 0;
/// Bits of `verdictDetails`.
const REPORT_RELEASES: u64 = 1;
const OVERRIDE: u64 = 2;
const OVERRIDE_WITH_REASON: u64 = 4;
/// Bits of `userAction`.
const OVERRIDDEN: u64 = 1;
const REPORTED: u64 = 2;
/// The help page of a rule that leaves the sender nothing to do.
const NOTHING_TO_DO: &str = "linkid=2131608";

#[derive(Debug, Clone, PartialEq)]
pub struct PolicyCase {
    violation: Value,
    html: String,
    /// What the admin wrote for the people who break the rule.
    pub text: Option<String>,
    pub help: Option<String>,
    pub conditions: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PolicyDecision {
    Override { reason: Option<String> },
    Report,
}

/// The service writes these as JSON text or as an object.
fn read(value: &Value) -> Value {
    match value.as_str() {
        Some(text) => serde_json::from_str(text).unwrap_or_default(),
        None => value.clone(),
    }
}

fn filled(value: &Value) -> Option<String> {
    let text = value.as_str()?.trim();
    (!text.is_empty()).then(|| text.to_owned())
}

/// The id of the sender's copy of the message.
pub fn sender_copy_id(violation: &Value) -> Option<String> {
    match &violation["genericStreamItemId"] {
        Value::Number(id) => Some(id.to_string()),
        id => filled(id),
    }
}

impl PolicyCase {
    /// `copy` is the message in the sender's own list. `None` when it has no words of the rule:
    /// Teams offers no choice then.
    pub fn new(violation: Value, copy: &Value) -> Option<PolicyCase> {
        let tip = &read(&copy["properties"]["genericStreamMetadata"])["policyTip"];
        if !tip.is_object() {
            return None;
        }
        let conditions = tip["matchedConditionDescriptions"].as_array();
        Some(PolicyCase {
            html: copy["content"].as_str().unwrap_or_default().to_owned(),
            text: filled(&tip["generalText"]),
            help: filled(&tip["complianceUrl"]),
            conditions: conditions
                .into_iter()
                .flatten()
                .filter_map(filled)
                .collect(),
            violation,
        })
    }

    fn verdict(&self) -> u64 {
        self.violation["verdictDetails"].as_u64().unwrap_or(0)
    }

    /// Everybody got the message; otherwise it was stopped.
    pub fn flagged(&self) -> bool {
        self.violation["state"].as_u64() == Some(FLAGGED)
    }

    pub fn may_override(&self) -> bool {
        self.verdict() & (OVERRIDE | OVERRIDE_WITH_REASON) != 0
    }

    pub fn needs_reason(&self) -> bool {
        self.verdict() & OVERRIDE_WITH_REASON != 0
    }

    /// Telling the admin that the rule is wrong here also sends or unflags the message.
    pub fn report_releases(&self) -> bool {
        self.verdict() & REPORT_RELEASES != 0
    }

    pub fn may_report(&self) -> bool {
        let help = self.help.as_deref().unwrap_or_default().to_lowercase();
        self.verdict() != 0 || !help.contains(NOTHING_TO_DO)
    }

    /// The message with the decision, which goes to Teams as an edit.
    fn decided(&self, message_id: &str, current: &Value, decision: &PolicyDecision) -> Value {
        let (reason, reported) = match decision {
            PolicyDecision::Override { reason } => (reason.as_deref(), false),
            PolicyDecision::Report => (None, true),
        };
        let released = !reported || self.report_releases();
        let html = if released || self.flagged() {
            self.html.as_str()
        } else {
            ""
        };
        let state = if released {
            json!(RELEASED)
        } else {
            self.violation["state"].clone()
        };
        let action = if released { OVERRIDDEN } else { 0 } | if reported { REPORTED } else { 0 };
        let mut violation = json!({
            "verdictDetails": self.violation["verdictDetails"],
            "dlpAction": self.violation["dlpAction"],
            "genericStreamItemId": self.violation["genericStreamItemId"],
            "state": state,
            "userAction": action,
        });
        if let Some(reason) = reason {
            violation["justificationText"] = json!(reason);
        }
        let mut body = edit_body(message_id, html, kept_properties(current, html));
        body["properties"]["policyViolation"] = violation;
        body
    }
}

impl<T: MessageTransport> Messages<T> {
    pub async fn policy_case(
        &self,
        conversation: &ConversationRef,
        message_id: &str,
    ) -> Result<Option<PolicyCase>> {
        let url = self.message_url(conversation, message_id);
        let violation = read(&self.current(&url).await?["properties"]["policyViolation"]);
        let Some(copy_id) = sender_copy_id(&violation) else {
            return Ok(None);
        };
        let copies = ConversationRef::chat(SENDER_COPIES);
        let copy = self.current(&self.message_url(&copies, &copy_id)).await?;
        Ok(PolicyCase::new(violation, &copy))
    }

    pub async fn decide_policy(
        &self,
        conversation: &ConversationRef,
        message_id: &str,
        case: &PolicyCase,
        decision: &PolicyDecision,
    ) -> Result<()> {
        let url = self.message_url(conversation, message_id);
        let current = self.current(&url).await?["properties"].take();
        self.put_again(&url, &case.decided(message_id, &current, decision))
            .await
    }
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::{PolicyCase, PolicyDecision};

    fn case(state: u64, verdict: u64) -> PolicyCase {
        let violation = json!({
            "state": state, "verdictDetails": verdict, "dlpAction": 3, "genericStreamItemId": "7",
        });
        let tip = json!({"policyTip": {
            "generalText": "Card numbers stay here.",
            "complianceUrl": " ",
            "matchedConditionDescriptions": ["Credit card number", ""],
        }});
        let copy = json!({
            "content": "<p>4111</p>",
            "properties": {"genericStreamMetadata": tip.to_string()},
        });
        PolicyCase::new(violation, &copy).unwrap()
    }

    #[test]
    fn the_words_of_the_rule_come_from_the_senders_copy() {
        let found = case(1, 4);
        assert_eq!(found.text.as_deref(), Some("Card numbers stay here."));
        assert_eq!(found.help, None);
        assert_eq!(found.conditions, ["Credit card number"]);
        assert_eq!(PolicyCase::new(json!({"state": 1}), &Value::Null), None);
    }

    #[test]
    fn the_verdict_says_what_the_sender_may_do() {
        let may = |verdict| {
            let case = case(1, verdict);
            let rights = (case.may_override(), case.needs_reason());
            (rights.0, rights.1, case.report_releases())
        };
        assert_eq!(may(0), (false, false, false));
        assert_eq!(may(1), (false, false, true));
        assert_eq!(may(2), (true, false, false));
        assert_eq!(may(5), (true, true, true));
        let mut nothing = case(1, 0);
        assert!(nothing.may_report());
        nothing.help = Some("https://go.microsoft.com/fwlink/?LinkId=2131608".into());
        assert!(!nothing.may_report());
    }

    #[test]
    fn only_a_decision_that_releases_a_stopped_message_sends_its_text() {
        let sent = |case: PolicyCase, decision| {
            let body = case.decided("42", &json!({}), &decision);
            let violation = &body["properties"]["policyViolation"];
            let numbers = (violation["state"].clone(), violation["userAction"].clone());
            let reason = violation["justificationText"].clone();
            (body["content"].clone(), numbers.0, numbers.1, reason)
        };
        let reason = Some("Test card".to_owned());
        assert_eq!(
            sent(case(1, 4), PolicyDecision::Override { reason }),
            (json!("<p>4111</p>"), json!(0), json!(1), json!("Test card"))
        );
        let report = PolicyDecision::Report;
        let nothing = Value::Null;
        assert_eq!(
            sent(case(1, 4), report.clone()),
            (json!(""), json!(1), json!(2), nothing.clone())
        );
        assert_eq!(
            sent(case(1, 1), report.clone()),
            (json!("<p>4111</p>"), json!(0), json!(3), nothing.clone())
        );
        assert_eq!(
            sent(case(2, 0), report),
            (json!("<p>4111</p>"), json!(2), json!(2), nothing)
        );
    }
}
