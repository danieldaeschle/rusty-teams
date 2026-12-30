//! Chats of people the account has not talked to yet. Teams holds them back ("in quarantine") until
//! the account accepts or blocks the person.
use serde_json::{Value, json};
use session::{Method, Request, SPACES, Scope, Session};

use crate::error::{Error, Result};
use crate::members::{threads_url, user_mri};
use crate::messages::{MessageTransport, SessionMessageTransport, encode, ensure_success};
use crate::pins::{CsaTransport, DEFAULT_REGION, SessionTransport};

const SKYPE_SCOPE: &str = "user_impersonation";

/// Whether the chat waits for an answer. `None`: the listing does not say.
pub fn is_chat_request(conversation: &Value) -> Option<bool> {
    let properties = conversation["memberProperties"].as_object()?;
    let relationship = match properties.get("relationshipState") {
        Some(Value::String(text)) => serde_json::from_str(text).ok()?,
        Some(value) => value.clone(),
        None => Value::Null,
    };
    Some(relationship["inQuarantine"].as_bool().unwrap_or(false))
}

pub struct ChatRequests<
    P: CsaTransport = SessionTransport,
    C: MessageTransport = SessionMessageTransport,
> {
    people: P,
    chats: C,
    settings_url: String,
    threads_url: String,
}

impl ChatRequests {
    pub fn new(session: &Session) -> Self {
        ChatRequests::with_transports(
            SessionTransport::with_scope(session, Scope::new(SPACES, SKYPE_SCOPE)),
            SessionMessageTransport::new(session),
            DEFAULT_REGION,
        )
    }
}

impl<P: CsaTransport, C: MessageTransport> ChatRequests<P, C> {
    pub fn with_transports(people: P, chats: C, region: &str) -> Self {
        ChatRequests {
            people,
            chats,
            settings_url: format!(
                "https://teams.cloud.microsoft/api/mt/{region}/beta/userSettings"
            ),
            threads_url: threads_url(region),
        }
    }

    pub async fn accept_person(&self, user_id: &str) -> Result<()> {
        self.manage("acceptlist", json!({ "add": [user_mri(user_id)] }))
            .await
    }

    /// A group or meeting chat is accepted for the account itself, not for the person who added it.
    pub async fn accept_group(&self, chat_id: &str, own_user_id: &str) -> Result<()> {
        let request = Request::with_body(
            Method::Put,
            format!(
                "{}/{}/members/{}",
                self.threads_url,
                encode(chat_id),
                user_mri(own_user_id)
            ),
            json!({ "relationshipState": "Accepted" }),
        );
        ensure_success(&self.chats.send(request).await?)
    }

    pub async fn block(&self, user_id: &str) -> Result<()> {
        self.manage("blocklist", json!({ "add": [user_mri(user_id)] }))
            .await
    }

    pub async fn unblock(&self, user_id: &str) -> Result<()> {
        self.manage("blocklist", json!({ "remove": [user_mri(user_id)] }))
            .await
    }

    /// Teams' "Manage VIPs": their messages come through "Do not disturb".
    pub async fn set_priority_contact(&self, user_id: &str, priority: bool) -> Result<()> {
        let change = if priority { "add" } else { "remove" };
        self.manage("breakthroughlist", json!({ change: [user_mri(user_id)] }))
            .await
    }

    /// The MRIs of the blocked people.
    pub async fn blocked(&self) -> Result<Vec<String>> {
        let url = format!("{}/blocklist", self.settings_url);
        let answer = self.people.send(Request::get(url.clone())).await?;
        ensure_success(&answer)?;
        crate::priority_contacts::parse_contact_list(&answer.body)
            .ok_or_else(|| Error::UnexpectedAnswer(format!("{url}: no list of blocked contacts")))
    }

    async fn manage(&self, list: &str, change: Value) -> Result<()> {
        let request = Request::with_body(
            Method::Post,
            format!("{}/{list}/manage", self.settings_url),
            change,
        );
        ensure_success(&self.people.send(request).await?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_chat_in_quarantine_is_a_request() {
        let state = |state: Value| json!({"memberProperties": {"relationshipState": state}});
        assert_eq!(
            is_chat_request(&state(json!({"inQuarantine": true}))),
            Some(true)
        );
        assert_eq!(
            is_chat_request(&state(json!("{\"inQuarantine\":true}"))),
            Some(true)
        );
        assert_eq!(
            is_chat_request(&state(json!({"inQuarantine": false}))),
            Some(false)
        );
        assert_eq!(
            is_chat_request(&json!({"memberProperties": {}})),
            Some(false)
        );
        assert_eq!(is_chat_request(&json!({})), None);
    }
}
