//! "Report this message": what somebody can say about a message, and the request that says it.
use serde_json::{Value, json};

use crate::error::Result;
use crate::messages::{ConversationRef, MessageTransport, Messages};

/// The longest explanation Teams web takes.
pub const MAX_EXPLANATION: usize = 250;

/// What the organization lets its people report.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ReportRights {
    pub inappropriate: bool,
    pub security_risk: bool,
    /// Saying that a warning about a link is wrong.
    pub wrong_warning: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReportReason {
    Inappropriate,
    SecurityRisk,
    NotASecurityRisk,
}

/// What Teams looks at before it offers a reason.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReportedMessage {
    pub own: bool,
    pub in_chat: bool,
    /// Teams warns about a link in it.
    pub link_warning: bool,
}

impl ReportRights {
    pub fn all() -> Self {
        ReportRights {
            inappropriate: true,
            security_risk: true,
            wrong_warning: true,
        }
    }

    /// In the order of Teams web. Nobody reports an own message, but its warning can be wrong.
    pub fn reasons(self, message: ReportedMessage) -> Vec<ReportReason> {
        // Off in channels in the settings that Teams web ships with.
        let wrong_warning = self.wrong_warning && message.link_warning && message.in_chat;
        let offered = [
            (
                ReportReason::Inappropriate,
                self.inappropriate && message.in_chat && !message.own,
            ),
            (ReportReason::NotASecurityRisk, wrong_warning),
            (
                ReportReason::SecurityRisk,
                self.security_risk && !message.own && !wrong_warning,
            ),
        ];
        let offered = offered.into_iter().filter(|(_, offered)| *offered);
        offered.map(|(reason, _)| reason).collect()
    }
}

/// Teams sends the explanation only with a wrong warning.
fn report_body(reason: ReportReason, explanation: &str, version: &str, now_ms: i64) -> Value {
    let key = match reason {
        ReportReason::Inappropriate => "reportMessage",
        ReportReason::SecurityRisk | ReportReason::NotASecurityRisk => "securityRisk",
    };
    let mut value = json!({"timestamp": now_ms.to_string(), "messageVersion": version});
    if reason == ReportReason::NotASecurityRisk {
        value["category"] = json!(["mu-fp"]);
        value["comments"] = json!(explanation);
    }
    json!({"userReportedData": {"key": key, "value": value}})
}

impl<T: MessageTransport> Messages<T> {
    /// The report names the version of the message, so the message is read first. An edit while
    /// the dialog is open counts: the app keeps no version of what it shows.
    pub async fn report_message(
        &self,
        conversation: &ConversationRef,
        message_id: &str,
        reason: ReportReason,
        explanation: &str,
    ) -> Result<()> {
        let url = self.message_url(conversation, message_id);
        let version = match &self.current(&url).await?["version"] {
            Value::String(version) => version.clone(),
            Value::Number(version) => version.to_string(),
            _ => String::new(),
        };
        let now_ms = chrono::Utc::now().timestamp_millis();
        self.put_again(
            &format!("{url}/properties?name=userReportedData"),
            &report_body(reason, explanation, &version, now_ms),
        )
        .await
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::ReportReason::{Inappropriate, NotASecurityRisk, SecurityRisk};
    use super::{ReportRights, ReportedMessage, report_body};

    #[test]
    fn the_reasons_follow_the_organization_and_the_message() {
        let received = ReportedMessage {
            own: false,
            in_chat: true,
            link_warning: false,
        };
        let own = ReportedMessage {
            own: true,
            ..received
        };
        let post = ReportedMessage {
            in_chat: false,
            ..received
        };
        let warned = ReportedMessage {
            link_warning: true,
            ..received
        };
        let all = ReportRights::all();
        assert!(ReportRights::default().reasons(warned).is_empty());
        assert_eq!(all.reasons(received), [Inappropriate, SecurityRisk]);
        assert_eq!(all.reasons(post), [SecurityRisk]);
        assert!(all.reasons(own).is_empty());
        assert_eq!(all.reasons(warned), [Inappropriate, NotASecurityRisk]);
        let warned_post = ReportedMessage {
            in_chat: false,
            ..warned
        };
        assert_eq!(all.reasons(warned_post), [SecurityRisk]);
        let own_warned = ReportedMessage {
            own: true,
            ..warned
        };
        assert_eq!(all.reasons(own_warned), [NotASecurityRisk]);
        let keeps_warnings = ReportRights {
            wrong_warning: false,
            ..all
        };
        assert_eq!(
            keeps_warnings.reasons(warned),
            [Inappropriate, SecurityRisk]
        );
    }

    #[test]
    fn only_a_wrong_warning_carries_the_explanation() {
        let risk = report_body(SecurityRisk, "lost", "7", 42);
        assert_eq!(
            risk,
            json!({"userReportedData": {"key": "securityRisk",
                "value": {"timestamp": "42", "messageVersion": "7"}}})
        );
        let inappropriate = report_body(Inappropriate, "", "7", 42);
        assert_eq!(inappropriate["userReportedData"]["key"], "reportMessage");
        let wrong = report_body(NotASecurityRisk, "our own site", "7", 42);
        let value = &wrong["userReportedData"]["value"];
        assert_eq!(wrong["userReportedData"]["key"], "securityRisk");
        assert_eq!(value["category"], json!(["mu-fp"]));
        assert_eq!(value["comments"], "our own site");
    }
}
