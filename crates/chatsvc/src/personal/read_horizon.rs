//! Personal Teams Free read horizon (#169), proven by a live probe on `48:notes` (2026-12-04).
//!
//! The consumer web client never wrote the horizon in the capture: every chat opened was
//! already read, so chatsvc only served `GET` requests. ADR 0031 still asks for a proven host,
//! method and body, so the route was probed from the signed-in page instead: `PUT`
//! `…/users/ME/conversations/{id}/properties?name=consumptionhorizon` with
//! `{"consumptionhorizon":"{arrival};{now};{messageId}"}` answered `200`, `GET` on the same
//! conversation read the value back byte for byte, and the previous value was restored.
//! The `;0` message part that [`crate::read_horizon::read_up_to`] writes was probed the same way.

use serde_json::json;
use session::{Method, Request, Session};

use super::cookie_fetch::PersonalCookieTransport;
use super::hosts::conversation_properties_url;
use super::protocol::{PersonalOperation, PersonalProtocol};
use crate::error::Result;
use crate::messages::{MessageTransport, ensure_success};
use crate::read_horizon;

/// Mark one consumer conversation read up to `horizon` (page-fetch, `X-Skypetoken` stays in the page).
pub async fn set_read_horizon(
    session: &Session,
    conversation_id: &str,
    horizon: &str,
) -> Result<()> {
    PersonalProtocol::new().ensure_researched(PersonalOperation::ReadReceipts)?;
    let answer = PersonalCookieTransport::new(session)
        .send(set_read_horizon_request(conversation_id, horizon))
        .await?;
    ensure_success(&answer)
}

pub fn set_read_horizon_request(conversation_id: &str, horizon: &str) -> Request {
    Request::with_body(
        Method::Put,
        set_read_horizon_url(conversation_id),
        json!({ read_horizon::PROPERTY_NAME: horizon }),
    )
}

pub fn set_read_horizon_url(conversation_id: &str) -> String {
    format!(
        "{}?name={}",
        conversation_properties_url(conversation_id),
        read_horizon::PROPERTY_NAME
    )
}

/// Set or clear one consumer conversation's unread bookmark (page-fetch, `X-Skypetoken` stays in
/// the page). Verified live on `48:notes` (2027-01-02).
pub async fn set_read_bookmark(
    session: &Session,
    conversation_id: &str,
    bookmark: &str,
) -> Result<()> {
    PersonalProtocol::new().ensure_researched(PersonalOperation::ReadReceipts)?;
    let answer = PersonalCookieTransport::new(session)
        .send(set_read_bookmark_request(conversation_id, bookmark))
        .await?;
    ensure_success(&answer)
}

pub fn set_read_bookmark_request(conversation_id: &str, bookmark: &str) -> Request {
    Request::with_body(
        Method::Put,
        set_read_bookmark_url(conversation_id),
        json!({ read_horizon::BOOKMARK_PROPERTY_NAME: bookmark }),
    )
}

pub fn set_read_bookmark_url(conversation_id: &str) -> String {
    format!(
        "{}?name={}",
        conversation_properties_url(conversation_id),
        read_horizon::BOOKMARK_PROPERTY_NAME
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn read_horizon_puts_the_property_on_the_conversation() {
        let request = set_read_horizon_request("48:notes", "8;10;0");
        assert_eq!(request.method, Method::Put);
        assert_eq!(
            request.url,
            "https://teams.live.com/api/chatsvc/consumer/v1/users/ME/conversations/48%3Anotes/properties?name=consumptionhorizon"
        );
        assert_eq!(
            request.body,
            Some(json!({ "consumptionhorizon": "8;10;0" }))
        );
    }

    #[test]
    fn read_bookmark_puts_the_property_on_the_conversation() {
        let request = set_read_bookmark_request("48:notes", "8;10;9");
        assert_eq!(request.method, Method::Put);
        assert_eq!(
            request.url,
            "https://teams.live.com/api/chatsvc/consumer/v1/users/ME/conversations/48%3Anotes/properties?name=consumptionHorizonBookmark"
        );
        assert_eq!(
            request.body,
            Some(json!({ "consumptionHorizonBookmark": "8;10;9" }))
        );

        let cleared = set_read_bookmark_request("48:notes", "0;10;0");
        assert_eq!(
            cleared.body,
            Some(json!({ "consumptionHorizonBookmark": "0;10;0" }))
        );
    }
}
