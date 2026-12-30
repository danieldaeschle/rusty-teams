//! What Teams does with a call that comes in during another one ("When you're in a call and receive
//! another call"). The service acts on it; a client only shows and saves the choice.
use serde_json::{Value, json};
use session::{Method, Request, SPACES, Scope, Session};

use crate::error::{Error, Result};
use crate::language_settings::with_headers;
use crate::messages::ensure_success;
use crate::pins::{CsaTransport, DEFAULT_REGION, SessionTransport};

const SKYPE_SCOPE: &str = "user_impersonation";

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum BusyOnBusy {
    PlayBusySignal,
    #[default]
    RingUser,
    RedirectAsUnansweredCall,
}

impl BusyOnBusy {
    pub const ALL: [BusyOnBusy; 3] = [
        BusyOnBusy::PlayBusySignal,
        BusyOnBusy::RingUser,
        BusyOnBusy::RedirectAsUnansweredCall,
    ];

    pub fn code(self) -> &'static str {
        match self {
            BusyOnBusy::PlayBusySignal => "PlayBusySignal",
            BusyOnBusy::RingUser => "RingUser",
            BusyOnBusy::RedirectAsUnansweredCall => "RedirectAsUnansweredCall",
        }
    }
}

pub struct BusyOnBusyClient<T: CsaTransport = SessionTransport> {
    transport: T,
    base_url: String,
}

impl BusyOnBusyClient {
    pub fn new(session: &Session) -> Self {
        BusyOnBusyClient::with_transport(
            SessionTransport::with_scope(session, Scope::new(SPACES, SKYPE_SCOPE)),
            DEFAULT_REGION,
        )
    }
}

impl<T: CsaTransport> BusyOnBusyClient<T> {
    pub fn with_transport(transport: T, region: &str) -> Self {
        BusyOnBusyClient {
            transport,
            base_url: format!("https://teams.cloud.microsoft/api/mt/{region}/beta"),
        }
    }

    /// `None`: the organization decides, so Teams does not show the setting.
    pub async fn read(&self) -> Result<Option<BusyOnBusy>> {
        let request = Request::with_body(
            Method::Post,
            format!("{}/users/useraggregatesettings", self.base_url),
            json!({"callingPolicy": true, "voiceAdminSettings": true}),
        );
        let answer = self.transport.send(with_headers(request)).await?;
        ensure_success(&answer)?;
        parse(&answer.body)
    }

    pub async fn write(&self, choice: BusyOnBusy) -> Result<()> {
        let request = Request::with_body(
            Method::Put,
            format!("{}/usersettings/SetBusyOnBusySetting", self.base_url),
            json!({"busyOnBusySetting": choice.code()}),
        );
        ensure_success(&self.transport.send(with_headers(request)).await?)
    }
}

fn parse(body: &Value) -> Result<Option<BusyOnBusy>> {
    if body["callingPolicy"]["value"]["busyOnBusyEnabledType"] != "UserOverride" {
        return Ok(None);
    }
    let voice = body["voiceAdminSettings"]["value"]
        .as_object()
        .ok_or_else(|| Error::UnexpectedAnswer("no voice settings of the account".into()))?;
    let Some(code) = voice.get("busyOnBusySetting").and_then(Value::as_str) else {
        return Ok(Some(BusyOnBusy::default()));
    };
    BusyOnBusy::ALL
        .into_iter()
        .find(|choice| choice.code() == code)
        .map(Some)
        .ok_or_else(|| Error::UnexpectedAnswer(format!("busyOnBusySetting: {code}")))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn settings(policy: &str, voice: Value) -> Value {
        json!({
            "callingPolicy": {"value": {"busyOnBusyEnabledType": policy}},
            "voiceAdminSettings": {"value": voice},
        })
    }

    #[test]
    fn the_choice_is_only_there_when_the_organization_allows_it() {
        let chosen = json!({"busyOnBusySetting": "PlayBusySignal"});
        for policy in ["Disabled", "Enabled", "Unanswered"] {
            assert_eq!(parse(&settings(policy, chosen.clone())).unwrap(), None);
        }
        assert_eq!(parse(&json!({})).unwrap(), None);
        assert_eq!(
            parse(&settings("UserOverride", chosen)).unwrap(),
            Some(BusyOnBusy::PlayBusySignal)
        );
        assert_eq!(
            parse(&settings("UserOverride", json!({}))).unwrap(),
            Some(BusyOnBusy::RingUser)
        );
    }

    #[test]
    fn an_unread_or_unknown_choice_is_an_error() {
        assert!(parse(&settings("UserOverride", Value::Null)).is_err());
        assert!(
            parse(&settings(
                "UserOverride",
                json!({"busyOnBusySetting": "New"})
            ))
            .is_err()
        );
    }
}
