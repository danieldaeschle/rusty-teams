//! Proven personal Teams Free hosts from a sanitised live capture (ADR 0027).
//! Thread and account ids are never hard-coded; callers pass conversation ids.

/// Origin of the personal web client.
pub const PERSONAL_ORIGIN: &str = "https://teams.live.com";

/// Chatsvc base for personal message read/write (`consumer` region).
pub const CHATSVC_CONVERSATIONS: &str =
    "https://teams.live.com/api/chatsvc/consumer/v1/users/ME/conversations";

/// Conversation list / delta feed (CSA updates).
/// Initial sync uses `syncToken=0`; an empty syncToken is rejected by the service.
pub const CSA_UPDATES_BASE: &str = "https://teams.live.com/api/csa/api/v3/teams/users/me/updates";
pub const CSA_UPDATES: &str =
    "https://teams.live.com/api/csa/api/v3/teams/users/me/updates?syncToken=0";

/// The CSA response returns the next token in `metadata.syncToken`. Reuse it until the
/// service rejects it; a rejected token falls back to the initial `0` sync.
pub fn csa_updates_url(token: Option<&str>) -> String {
    let token = token
        .filter(|token| !token.is_empty() && *token != "0")
        .unwrap_or("0");
    format!("{CSA_UPDATES_BASE}?syncToken={}", encode_component(token))
}

/// Middle-tier people lookup (New chat). Needs the page MSAL `mtsvc` bearer plus SkypeToken.
pub const PEOPLE_SEARCH_USERS: &str = "https://teams.live.com/api/mt/beta/users/searchUsers";

/// Notes chat id used by the personal client (self notes).
pub const NOTES_CONVERSATION_ID: &str = "48:notes";

pub fn messages_url(conversation_id: &str) -> String {
    format!(
        "{}/{}/messages",
        CHATSVC_CONVERSATIONS,
        encode_component(conversation_id)
    )
}

pub fn notes_messages_url() -> String {
    messages_url(NOTES_CONVERSATION_ID)
}

pub fn conversation_properties_url(conversation_id: &str) -> String {
    format!(
        "{}/{}/properties",
        CHATSVC_CONVERSATIONS,
        encode_component(conversation_id)
    )
}

fn encode_component(value: &str) -> String {
    percent_encoding::utf8_percent_encode(value, percent_encoding::NON_ALPHANUMERIC).to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn messages_url_encodes_thread_separators() {
        assert_eq!(
            messages_url("48:notes"),
            "https://teams.live.com/api/chatsvc/consumer/v1/users/ME/conversations/48%3Anotes/messages"
        );
    }

    #[test]
    fn csa_updates_is_on_teams_live() {
        assert!(CSA_UPDATES.starts_with(PERSONAL_ORIGIN));
        assert!(CSA_UPDATES.contains("/api/csa/"));
        assert!(CSA_UPDATES.contains("syncToken=0"));
    }

    #[test]
    fn csa_updates_url_defaults_to_the_initial_sync() {
        assert_eq!(csa_updates_url(None), CSA_UPDATES);
        assert_eq!(csa_updates_url(Some("")), CSA_UPDATES);
        assert_eq!(csa_updates_url(Some("0")), CSA_UPDATES);
    }

    #[test]
    fn csa_updates_url_encodes_a_returned_token() {
        assert_eq!(
            csa_updates_url(Some("a+b/c=")),
            "https://teams.live.com/api/csa/api/v3/teams/users/me/updates?syncToken=a%2Bb%2Fc%3D"
        );
    }
}
