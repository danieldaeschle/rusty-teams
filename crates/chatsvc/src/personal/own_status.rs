//! The own status of a Teams Free account (#984).
//!
//! Teams web writes it to `teams.live.com/ups/global/v1` with the same bodies a work account uses.
//! The page script adds the SkypeToken and the bearer of the middle tier, and puts the address of
//! the account's own region in place of `global`.

use chrono::Utc;
use serde_json::Value;
use session::{ApiResponse, Request, Scope, Session};

use super::cookie_fetch::PersonalCookieTransport;
use super::presence::{
    CONSUMER_CLIENT_TYPE, CONSUMER_CLIENT_TYPE_HEADER, accounts_of, mri_for_user_id,
};
use crate::cards::CardTransport;
use crate::error::Result;
use crate::messages::MessageTransport;
use crate::presence::{
    ENDPOINT_ID_HEADER, PresenceEndpoint, PresenceService, PresenceStatus, parse_status,
};

const PERSONAL_PRESENCE_BASE: &str = "https://teams.live.com/ups/global/v1";

/// Adds what Teams web sends with every request to the consumer presence service.
pub struct PersonalPresenceTransport<T> {
    inner: T,
    endpoint_id: Option<String>,
}

impl<T: MessageTransport> CardTransport for PersonalPresenceTransport<T> {
    async fn send(&self, mut request: Request, _scope: Scope) -> Result<ApiResponse> {
        let mut add = |name: &str, value: &str| {
            let present = request.headers.iter().any(|(sent, _)| sent == name);
            if !present {
                request.headers.push((name.to_owned(), value.to_owned()));
            }
        };
        add(CONSUMER_CLIENT_TYPE_HEADER, CONSUMER_CLIENT_TYPE);
        add("x-ms-client-type", "cdlworker");
        add("behavioroverride", "redirectAs404");
        if let Some(endpoint_id) = &self.endpoint_id {
            add(ENDPOINT_ID_HEADER, endpoint_id);
        }
        self.inner.send(request).await
    }
}

/// `endpoint_id` is the one of the live connection, once there is one.
pub fn presence_service(
    session: &Session,
    endpoint_id: Option<String>,
) -> PresenceService<PersonalPresenceTransport<PersonalCookieTransport>> {
    presence_service_with(PersonalCookieTransport::new(session), endpoint_id)
}

pub fn presence_service_with<T: MessageTransport>(
    inner: T,
    endpoint_id: Option<String>,
) -> PresenceService<PersonalPresenceTransport<T>> {
    let endpoint = PresenceEndpoint {
        base: PERSONAL_PRESENCE_BASE.to_owned(),
        resource: super::PERSONAL_ORIGIN.to_owned(),
    };
    PresenceService::at(PersonalPresenceTransport { inner, endpoint_id }, endpoint)
}

pub async fn own_status(session: &Session, user_id: &str) -> Result<PresenceStatus> {
    let transport = PersonalCookieTransport::new(session);
    let accounts = accounts_of(&transport, &[user_id.to_owned()]).await?;
    parse_status(
        &Value::Array(accounts),
        &mri_for_user_id(user_id),
        Utc::now(),
    )
}
